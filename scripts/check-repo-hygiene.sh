#!/usr/bin/env bash
# ============================================================
#  Fitness function de higiene do repositório.
#
#  Existe porque já aconteceu: uma chave privada TLS e um `.pyc` estavam
#  seguidos no git. Nenhum dos dois foi posto lá de má-fé — foram um `git add`
#  distraído num directório que ainda não estava no `.gitignore`. Um portão
#  automático apanha isso no minuto seguinte, em vez de meses depois.
#
#  Os pontos 1–5 verificam o que está SEGUIDO no índice (o que sai num clone
#  hoje). Ficheiros locais não seguidos são problema de ninguém.
#
#  O ponto 6 verifica o HISTÓRICO, e existe porque os pontos 1–5 não bastam:
#  `git rm --cached` tira do índice e NÃO tira do histórico. A chave que já lá
#  está continua alcançável em todos os commits que a levaram — e este
#  repositório é público. Sem esta verificação, uma fuga desaparece do portão
#  no instante em que alguém a «resolve» com um `git rm`, que é exactamente o
#  que aconteceu em 3b80b8a.
#
#  Uso:  bash scripts/check-repo-hygiene.sh
# ============================================================
set -uo pipefail
cd "$(dirname "$0")/.."
fail=0

# 1) Nenhum material de chave privada seguido — de dev também não. Uma chave
#    num repositório é uma chave comprometida: qualquer clone a tem.
keys=$(git ls-files -- '*.key' '*.pem' '*.p12' '*.pfx' '*.jks' 'id_rsa*' 'id_ed25519*' 2>/dev/null)
if [ -n "$keys" ]; then
  echo "✗ higiene: material de chave privada SEGUIDO no git:"
  echo "$keys" | sed 's/^/     /'
  echo "     Gera-o localmente (ver 'make certs') e põe o directório no .gitignore."
  fail=1
fi

# 2) Cabeçalho PEM de chave privada dentro de QUALQUER ficheiro seguido —
#    apanha a chave colada num .yaml, .env.example ou README, que a extensão
#    do ponto 1 não vê.
#
#    Duas precisões que a primeira versão não tinha e que a faziam acusar-se a
#    si própria: o padrão é ancorado ao INÍCIO DA LINHA (é assim que um PEM a
#    sério começa; uma menção em prosa não), e este ficheiro fica de fora da
#    busca, porque contém o padrão por definição. Um portão que dispara sobre
#    si mesmo não é rigor — é ruído, e ruído acaba desligado.
pem_hits=$(git grep -lI -e '^-----BEGIN [A-Z ]*PRIVATE KEY-----' \
             -- . ':(exclude)scripts/check-repo-hygiene.sh' 2>/dev/null || true)
if [ -n "$pem_hits" ]; then
  echo "✗ higiene: cabeçalho de CHAVE PRIVADA dentro de ficheiros seguidos:"
  echo "$pem_hits" | sed 's/^/     /'
  fail=1
fi

# 3) Artefactos compilados / gerados não se versionam.
arts=$(git ls-files -- '*.pyc' '*.pyo' '*.class' '*.o' '*.so' '*.rlib' '__pycache__/*' 'web/dist/*' 'server/target/*' 2>/dev/null)
if [ -n "$arts" ]; then
  echo "✗ higiene: artefactos compilados SEGUIDOS no git:"
  echo "$arts" | sed 's/^/     /'
  fail=1
fi

# 4) Dumps de base de dados — dados de utilizador, nunca no repo.
dumps=$(git ls-files -- 'backups/*' '*.dump' 2>/dev/null)
if [ -n "$dumps" ]; then
  echo "✗ higiene: dumps de base de dados SEGUIDOS no git:"
  echo "$dumps" | sed 's/^/     /'
  fail=1
fi

# 5) As migrações têm de ser uma sequência SEM buracos nem números repetidos.
#    Um número repetido em duas branches faz o `sqlx migrate` divergir entre
#    ambientes — falha tardia, no deploy, e não no CI.
nums=$(ls server/migrations/*.sql 2>/dev/null | sed -E 's/.*\/([0-9]{4})_.*/\1/' | sort)
dups=$(echo "$nums" | uniq -d)
if [ -n "$dups" ]; then
  echo "✗ higiene: número de migração REPETIDO: $(echo "$dups" | tr '\n' ' ')"
  fail=1
fi
prev=0
for n in $nums; do
  cur=$((10#$n))
  if [ "$cur" -ne $((prev + 1)) ]; then
    echo "✗ higiene: buraco na sequência de migrações — depois de $(printf '%04d' $prev) vem $n"
    fail=1
  fi
  prev=$cur
done

# 5. Catálogo de regressões: números ÚNICOS e referências que existem.
#    Mesma razão das migrações, e a mesma causa: duas branches acrescentam ao
#    fim do ficheiro e o git funde sem conflito, porque as linhas não colidem.
#    O resultado são dois R49 a falar de coisas diferentes — e um `Ver R49` no
#    HARNESS.md que passa a apontar para as duas. Aconteceu; ver R59.
CAT=docs/reference/regressions.md
if [ -f "$CAT" ]; then
  rnums=$(grep -oE '^### R[0-9]+' "$CAT" | grep -oE '[0-9]+' | sort -n)
  rdups=$(echo "$rnums" | uniq -d)
  if [ -n "$rdups" ]; then
    echo "✗ higiene: número de regressão REPETIDO no catálogo: $(echo "$rdups" | sed 's/^/R/' | tr '\n' ' ')"
    fail=1
  fi
  # Uma referência `R<n>` fora do catálogo tem de ter entrada no catálogo.
  refs=$(grep -rhoE '\bR[0-9]{1,3}\b' --include='*.rs' --include='*.tsx' --include='*.ts' \
           --include='*.mjs' --include='*.md' --include='*.sql' --include='*.sh' \
           --exclude-dir=node_modules --exclude-dir=target . 2>/dev/null \
         | grep -oE '[0-9]+' | sort -n -u)
  # `<<<` e não `echo "$rnums" | grep -q` (R298): o `grep -q` sai à primeira
  # correspondência, o `echo` do bash escreve uma linha de cada vez e morre com
  # SIGPIPE a meio, e com `pipefail` isso lia-se como «não encontrado».
  for r in $refs; do
    grep -qx "$r" <<<"$rnums" || {
      echo "✗ higiene: referência a R$r sem entrada no catálogo (renumeração perdida?)"
      fail=1
    }
  done
fi

# 6. Todo o teste ponta-a-ponta ou corre no CI, ou tem razão escrita.
#    Um teste que existe e nunca corre não é portão nenhum — o `estudio.mjs`
#    esteve comprometido sem correr uma única vez e os seis jobs davam verde
#    na mesma (R72). Compara-se o inventário do que EXISTE com o do que CORRE.
#
#    Duas saídas válidas, e são deliberadamente diferentes:
#      - `scripts/e2e-fora-do-ci.txt` — para um TESTE que não corre, com a razão.
#        Mesmo padrão do `rotas-publicas.txt`.
#      - `MÓDULO DE APOIO` no cabeçalho — para o que NÃO é um teste. Fica no
#        próprio ficheiro porque é lá que quem o abre a lê, e porque uma lista
#        de nomes de módulos de apoio só cresce e ninguém a poda.
WF=.github/workflows/ci.yml
EXC=scripts/e2e-fora-do-ci.txt
if [ -f "$WF" ] && [ -d web/e2e ]; then
  for f in web/e2e/*.mjs; do
    n=$(basename "$f")
    # Módulos de apoio, não testes — declarados no próprio cabeçalho.
    case "$n" in pg.mjs|harness*.mjs) continue;; esac
    cabecalho=$(head -20 "$f")
    grep -q "MÓDULO DE APOIO" <<<"$cabecalho" && continue
    grep -q "web/e2e/$n" "$WF" && continue
    # `awk` com comparação EXACTA do primeiro campo, e não `grep -qE "^$n . .+"`.
    # Duas razões, ambas mordidas:
    #   - o separador do ledger é `·` (U+00B7, dois bytes). Sob `LC_CTYPE=C` o `.`
    #     casa UM byte, o segundo byte não é o espaço que o padrão pede, e o
    #     portão acusava de «sem razão» 26 testes que têm a razão escrita. Dava
    #     verde no runner Ubuntu e vermelho em quem mede no macOS (R312).
    #   - `$n` ia para dentro de uma regex com os `.` do nome como curingas, e
    #     `$1 == n` compara a cadeia de texto.
    # `NF >= 3` mantém o que o portão existe para exigir: nome, separador E razão
    # — uma linha com o nome e nada escrito continua a não valer como excepção.
    [ -f "$EXC" ] && awk -v n="$n" '$1 == n && NF >= 3 { achou = 1 }
                                    END { exit !achou }' "$EXC" && continue
    echo "✗ higiene: $n não corre no CI nem tem razão em $EXC"
    fail=1
  done
fi

# 6. Material de chave privada no HISTÓRICO, não só no índice.
#
#    O ponto 1 vê o que sai num clone HOJE. Este vê o que sai num `git log`, que
#    é o que um atacante lê. As duas chaves de dev que já cá estiveram saíram do
#    índice em 3b80b8a e continuam alcançáveis em quatro commits — o ponto 1
#    ficou verde no minuto seguinte e a exposição não mudou nada.
#
#    Cada caminho encontrado tem de estar em scripts/leaked-keys-accepted.txt,
#    com a razão e a data escritas. É o mesmo padrão do rustsec-accepted.txt: o
#    portão não impede a decisão, impede a decisão SILENCIOSA.
#
#    Limite honesto desta verificação: procura por CAMINHO, não por conteúdo.
#    Uma chave colada dentro de um `notas.txt` do histórico não é apanhada aqui
#    — para o índice, é o ponto 2 que a apanha; para o histórico, seria preciso
#    ler todos os blobs, e isso não cabe num portão de CI. Preferimos dizê-lo a
#    dar uma garantia que não temos.
LEDGER=scripts/leaked-keys-accepted.txt
hist_keys=$(git rev-list --objects --all 2>/dev/null \
            | sed 's/^[0-9a-f]\{40,\} //' \
            | grep -iE '(^|/)(id_rsa|id_ed25519|id_ecdsa)[^/]*$|\.(key|pem|p12|pfx|jks)$' \
            | sort -u || true)
aceites=$(grep -v '^#' "$LEDGER" 2>/dev/null || true)
for p in $hist_keys; do
  # `-F -x` porque o ledger guarda caminhos literais, um por linha; sem isto um
  # `.` do caminho passava a curinga e um caminho novo podia casar com a linha
  # de outro.
  if ! grep -qFx "$p" <<<"$aceites"; then
    echo "✗ higiene: CHAVE PRIVADA no histórico do git, sem decisão escrita: $p"
    echo '     Um "git rm" NÃO a remove do histórico. Trata-a como comprometida:'
    echo "     roda-a, e depois ou reescreves o histórico (force-push, parte todos"
    echo "     os clones) ou acrescentas uma linha a $LEDGER com a razão."
    fail=1
  fi
done

# 7. Segredos PARTILHADOS queimados não voltam a ficheiros de deploy (R154).
#
#    O ponto 6 vê chaves por caminho. Um segredo partilhado não tem caminho: o
#    `VOICE_INTERNAL_SECRET` esteve numa linha do deploy/k8s/01-config.yaml,
#    num repositório público, e quem o lesse validava PINs e injectava CDRs.
#    Cada valor de scripts/leaked-secrets-accepted.txt está queimado e tem a
#    decisão escrita lá; o que este ponto impede é que volte a entrar num
#    ficheiro seguido — o «copia do exemplo antigo» que o reintroduz.
#
#    Ficam de fora os sítios que o nomeiam DE PROPÓSITO para o recusar: o
#    próprio livro, este script, o código do servidor (a lista de recusa e o
#    teste) e a documentação que explica a rotação.
#
#    Limite honesto: só apanha valores que já sabemos queimados. Um segredo NOVO
#    escrito num manifesto não é detectado aqui — isso é revisão.
SLEDGER=scripts/leaked-secrets-accepted.txt
if [ -f "$SLEDGER" ]; then
  while IFS= read -r valor; do
    case "$valor" in ''|'#'*) continue;; esac
    hits=$(git grep -lIF -e "$valor" -- . \
             ':(exclude)scripts/leaked-secrets-accepted.txt' \
             ':(exclude)scripts/check-repo-hygiene.sh' \
             ':(exclude)server/src' ':(exclude)docs' 2>/dev/null || true)
    if [ -n "$hits" ]; then
      echo "✗ higiene: segredo QUEIMADO ($SLEDGER) de volta a ficheiros seguidos:"
      echo "$hits" | sed 's/^/     /'
      echo "     Está publicado no histórico; o servidor recusa-o. Gera um novo fora do repo."
      fail=1
    fi
  done < "$SLEDGER"
fi

# R119 — um SYMLINK para fora do repositório entrou na `main` e ficou lá.
#
# Era `web/node_modules -> /tmp/wtp2/web/node_modules`, o atalho que eu usava
# para partilhar dependências entre worktrees. Um `git add -A web` levou-o, e o
# `.gitignore` não o travou porque a linha era `web/node_modules/` — a barra
# final faz o padrão casar só com um DIRECTÓRIO, e um symlink não é um
# directório.
#
# Quem clonasse o repositório ficava com um link pendurado para um caminho que
# não existe na máquina dele. O CI não deu por nada: o `npm ci` substitui a
# pasta e segue.
#
# A regra é geral, não sobre `node_modules`: nenhum caminho versionado pode
# apontar para fora da árvore. Um symlink relativo dentro do repositório é
# legítimo; um absoluto, ou um que suba acima da raiz, é a máquina de alguém a
# entrar no repositório.
#
# Normaliza um caminho relativo — resolve `.` e `..` por TEXTO, sem tocar no
# disco (o alvo não tem de existir) e sem GNU coreutils.
#
# Substitui um `realpath -m --relative-to="$PWD"`: nenhuma das duas opções
# existe no `realpath` do BSD, que é o do macOS. Lá a chamada falhava sempre, o
# `|| echo ".."` dava-lhe o veredicto PIOR, e o portão acusava de «a sair da
# árvore» as 13 ligações legítimas do chart Helm — as que o comentário três
# linhas abaixo dá explicitamente por boas. Verde no runner Ubuntu, vermelho em
# quem mede no macOS: a pior avaria possível num portão, porque ensina a não
# acreditar nele. Medido a 2026-12-01; ver R312.
#
# Só expansão de parâmetros: nada de subprocesso por symlink, nada de
# globbing sobre o caminho, e corre no bash 3.2 que o macOS traz.
normaliza_caminho() {
  local resto="$1" saida="" seg
  while [ -n "$resto" ]; do
    seg="${resto%%/*}"
    if [ "$seg" = "$resto" ]; then resto=""; else resto="${resto#*/}"; fi
    case "$seg" in
      ''|.) continue ;;
      ..)
        # Sobe um nível. Se já não há de onde subir, o `..` acumula — e é
        # isso que faz o veredicto de «saiu da árvore» abaixo.
        if [ -z "$saida" ] || [ "${saida##*/}" = ".." ]; then
          saida="${saida:+$saida/}.."
        elif [ "${saida%/*}" = "$saida" ]; then
          saida=""
        else
          saida="${saida%/*}"
        fi
        ;;
      *) saida="${saida:+$saida/}$seg" ;;
    esac
  done
  # Vazio = a própria raiz do repositório; o GNU dá `.` e os dois estão DENTRO
  # da árvore (nenhum casa com o veredicto abaixo). `.` para não devolver uma
  # cadeia vazia a quem leia isto a seguir.
  printf '%s\n' "${saida:-.}"
}
while IFS= read -r caminho; do
  [ -z "$caminho" ] && continue
  # O alvo lê-se do ÍNDICE (`:caminho`) e não do `HEAD`: um symlink acabado de
  # adicionar ainda não está em commit nenhum, e era assim que ele entrava. O
  # `readlink` é a rede se o índice não o tiver; `cat` não serve — segue o link
  # e devolve vazio quando o alvo não existe, que é justamente o caso mau.
  alvo=$(git cat-file -p ":$caminho" 2>/dev/null || readlink "$caminho" 2>/dev/null)
  case "$alvo" in
    /*)
      echo "✗ higiene: SYMLINK ABSOLUTO versionado: $caminho -> $alvo"
      echo "     Aponta para a máquina de quem o criou. Quem clonar fica com um"
      echo "     link pendurado. Se era um atalho de trabalho, tem de sair do índice:"
      echo "     git rm --cached $caminho"
      fail=1
      ;;
    *../*|../*)
      # Um `../` só é mau se o caminho, RESOLVIDO a partir da pasta do link,
      # sair da raiz. O padrão sozinho recusava também as ligações relativas
      # que ficam cá dentro (deploy/helm/delonix-meet/files/voice/* → voice/*),
      # que o parágrafo acima dá por legítimas.
      destino=$(normaliza_caminho "$(dirname "$caminho")/$alvo")
      case "$destino" in
        ..|../*|/*)
          echo "✗ higiene: SYMLINK versionado a SAIR da árvore: $caminho -> $alvo"
          fail=1
          ;;
      esac
      ;;
  esac
done <<EOF_SYMLINKS
$(git ls-files -s | awk '$1 == "120000" { $1=$2=$3=""; sub(/^[ \t]+/,""); print }')
EOF_SYMLINKS

# R106 — um arnês de mutação morto a meio deixa o produto SABOTADO na árvore, e
# o marcador é a única prova que sobrevive a um SIGKILL. Se ele está aqui, ou a
# corrida ainda vai a meio (e ninguém devia estar a fazer commit), ou morreu e o
# ficheiro que ele nomeia está mutado.
if [ -f scripts/.mutante-em-voo.json ]; then
  alvo=$(sed -n 's/.*"caminho":"\([^"]*\)".*/\1/p' scripts/.mutante-em-voo.json)
  echo "✗ higiene: ha um mutante em voo — $alvo pode estar SABOTADO"
  echo "     Corre \`node scripts/mutantes.mjs\` (restaura sozinho ao arrancar)"
  echo "     ou devolve o ficheiro com \`git checkout $alvo\` e apaga o marcador."
  fail=1
fi

# R189 — um merge resolvido só no primeiro bloco deixou marcadores de conflito
# num .md empurrado, e nenhum portão reparou (o docs-drift lê tabelas, não o
# ficheiro inteiro). Linha a começar por `<<<<<<< ` ou `>>>>>>> ` num ficheiro
# seguido é sempre um conflito por resolver — em código compila mal, em docs passa.
marcadores=$(git grep -nE '^(<<<<<<< |>>>>>>> )' -- . ':!scripts/check-repo-hygiene.sh' 2>/dev/null || true)
if [ -n "$marcadores" ]; then
  echo "✗ higiene: marcadores de conflito por resolver em ficheiros seguidos:"
  echo "$marcadores" | head -10 | sed 's/^/     /'
  fail=1
fi

# R298, R303 — nenhum script decide pelo estado de um `… | grep -q`.
#
# Os scripts de bash do repo correm com `pipefail` (o `motor.sh` por via de
# quem o inclui). Um `grep -q` sai à primeira correspondência; se o produtor ainda
# estiver a escrever, morre com SIGPIPE, o pipeline dá erro, e o `||` ou o `&&`
# a seguir lê «não encontrado» quando a resposta era «encontrado». Este
# ficheiro acusou assim referências a regressões que existiam, em 4 corridas
# de 50 (R298); o `make cluster` disse «falta a imagem» com a imagem lá, nas
# condições e com as contagens que a R303 regista.
# A forma segura não tem produtor que possa morrer: `grep -q … <<<"$variavel"`
# ou `grep -q … ficheiro`. Onde o estado do produtor contava, continua a
# contar: `v=$(produtor) && grep -q … <<<"$v"`.
#
# Vale para todos os `.sh` seguidos (e para os novos ainda por seguir), e não
# só para os portões nem só para `scripts/`: a regex não distingue
# um veredicto de um ciclo de espera, e um «às vezes falha» numa prova de voz
# custa o mesmo hábito de correr outra vez até dar verde.
#
# Vê o `grep`, o `egrep` e o `fgrep`, com caminho, com `command`/`xargs` ou
# uma variável à frente, e o `-q` em qualquer posição entre as opções — na
# mesma linha da barra, ou na linha de código seguinte quando a anterior acaba
# na barra (com ou sem `\`, com ou sem um comentário depois dela; linhas em
# branco e de comentário pelo meio não contam).
#
# Limite honesto: não distingue uma barra dentro de uma cadeia de texto ou de
# um heredoc (falha fechado), e não vê o `grep -q` dentro de `{ …; }` ou de
# `( … )`, atrás de outro comando (`timeout 5 grep -q`), nem o `-q` depois de
# um padrão que tenha `|` ou `)`. Um `| head -1` cujo estado decida alguma
# coisa, ou outro consumidor que saia cedo (`grep -m`, `awk … exit`), é
# revisão.
grep_q='([A-Za-z_]+=[^[:space:]]*[[:space:]]+)*((command|xargs)[[:space:]]+)?([^[:space:]|]*/)?[ef]?grep[[:space:]]([^|;&)]*[[:space:]])?(-[A-Za-z0-9]*q[A-Za-z0-9]*|--quiet|--silent)([[:space:];)|&]|$)'
shs=()
while IFS= read -r f; do [ -f "$f" ] && shs+=("$f"); done < <(git ls-files -co --exclude-standard -- '*.sh')
pipes_q=$(grep -nHE "(^|[^|])\\|&?[[:space:]]*$grep_q" "${shs[@]}" \
          | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#' || true)
# A barra no fim de uma linha e o `grep -q` no princípio da seguinte.
pipes_q2=$(awk -v cmd="^[[:space:]]*$grep_q" '
  FNR == 1 { barra = 0 }
  /^[[:space:]]*(#.*)?$/ { next }
  barra && $0 ~ cmd { print FILENAME ":" FNR ":" $0 }
  { barra = ($0 ~ /[^|]\|&?[[:space:]]*(\\|#.*)?$/) }' "${shs[@]}") ||
  { echo "✗ higiene: o awk do portão do \`grep -q\` falhou — o portão não olhou"; fail=1; }
pipes_q=$(printf '%s\n%s\n' "$pipes_q" "$pipes_q2" | sed '/^$/d')
if [ -n "$pipes_q" ]; then
  echo "✗ higiene: um script decide pelo estado de um pipe para \`grep -q\`, com pipefail (SIGPIPE dá falso «não encontrado»):"
  echo "$pipes_q" | sed 's/^/     /'
  echo '     Lê para uma variável e usa `grep -q … <<<"$variavel"` (com `v=$(produtor) && …` se o estado do produtor contar).'
  fail=1
fi

# ---------------------------------------------------------------------------
#  O namespace é `ngolacloud-meet` (ADR-0021). Sem referências ao antigo.
#
#  Esta catraca varre TODOS os ficheiros versionados (`git ls-files`) e NÃO
#  uma lista de extensões — porque foi exactamente assim que o rename falhou
#  duas vezes: a primeira passagem enumerou `*.yaml *.yml *.md *.sh Makefile
#  *.conf` e deixou de fora as formas inline e os nomes DNS; a segunda deixou
#  de fora os `*.j2`, e seis templates do Ansible ficaram a apontar para um
#  namespace que já não existe. Um rename por lista de extensões é um rename
#  que não acaba.
#
#  O que NÃO conta, e porquê: nomes de objectos e de crates (`delonix-meet-*`),
#  o nome do chart, as imagens `delonix-meet/<algo>`, o realm do coturn, a
#  string de derivação HMAC `delonix-meet/derive/` — essa última mudaria todas
#  as chaves derivadas que existem — e o nome do Ingress do laboratório.
# ---------------------------------------------------------------------------
ns_velho=$(git ls-files -z -- . ':!scripts/check-repo-hygiene.sh' | xargs -0 grep -nE 'namespace: *delonix-meet([,} ]|$)|\.delonix-meet\.svc|-n +delonix-meet([ ,)]|$)|--namespace[= ]delonix-meet([ ,)]|$)|matchNames: *\[delonix-meet\]|namespace="delonix-meet"|namespace `?delonix-meet([` ,)]|$)' 2>/dev/null || true)
if [ -n "$ns_velho" ]; then
  echo "✗ higiene: referências ao namespace ANTIGO «delonix-meet» (o namespace é ngolacloud-meet, ADR-0021):"
  echo "$ns_velho" | sed 's/^/     /' | head -20
  echo '     Nomes de objectos, crates, imagens e a string de derivação HMAC NÃO contam — só namespaces e nomes DNS.'
  fail=1
fi

# ---------------------------------------------------------------------------
# Um documento seguido NÃO pode estar vazio.
#
# Isto custou um plano inteiro: um script de edição escreveu 0 bytes por cima
# de `docs/plano-mcp-2026-10-13.md` (9335 → 0) e o ficheiro foi commitado e
# fundido assim. NENHUM portão deu por isso — o drift compara nomes de módulos
# e migrações, não o conteúdo —, e só se viu dias depois, ao tentar editá-lo.
# Um `.md` vazio nunca é intencional: ou tem texto, ou não devia estar seguido.
# ---------------------------------------------------------------------------
vazios=$(git ls-files -z -- '*.md' '*.sql' '*.sh' | while IFS= read -r -d "" f; do
  [ -f "$f" ] && [ ! -s "$f" ] && echo "$f"
done)
if [ -n "$vazios" ]; then
  echo "✗ higiene: ficheiros seguidos VAZIOS (0 bytes) — provavelmente escritos por engano:"
  echo "$vazios" | sed 's/^/     /'
  echo "     Repõe o conteúdo (git show <commit>:<ficheiro>) ou deixa de o seguir."
  fail=1
fi

[ "$fail" = 0 ] && echo "✓ higiene do repositório: sem chaves, artefactos ou dumps seguidos; migrações e regressões sem duplicados; sem mutantes em voo; sem marcadores de conflito; nenhum script a decidir por um pipe para «grep -q»; sem symlinks para fora da árvore; fugas de chave no histórico todas com decisão escrita; nenhum segredo queimado de volta aos ficheiros; nenhuma referência ao namespace antigo; nenhum documento seguido a zero bytes"
exit $fail
