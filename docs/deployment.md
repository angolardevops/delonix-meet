# Delonix Meet — Guia de Deployment

Guia único para pôr o Delonix Meet a correr, do portátil ao cluster. Escolhe o
**cenário**, segue os passos dessa secção, e valida com a [checklist final](#8-verificação-e-go-live).

> **Já em produção e só queres publicar código novo?**
> `bash deploy/deploy.sh` (single-host) ou `make image-push && make pin` (Kubernetes).
> Salta para [§9 Operação](#9-operação).

**Índice**

1. [Escolher o cenário](#1-escolher-o-cenário)
2. [Pré-requisitos](#2-pré-requisitos)
3. [Configuração — todas as variáveis](#3-configuração--todas-as-variáveis)
4. [A rede de media (a parte que mais falha)](#4-a-rede-de-media-a-parte-que-mais-falha)
5. [Cenário A — Single-host](#5-cenário-a--single-host-systemd--nginx)
6. [Cenário B — Kubernetes](#6-cenário-b--kubernetes)
7. [Integração Odoo](#7-integração-odoo)
8. [Verificação e go-live](#8-verificação-e-go-live)
9. [Operação](#9-operação)
10. [Diagnóstico de avarias](#10-diagnóstico-de-avarias)

---

## 1. Escolher o cenário

| Cenário | Quando | Comando de entrada | Detalhe |
|---|---|---|---|
| **Zero-touch** | Primeira vez, 1 ou N hosts. IP/DNS/TLS/segredos automáticos | `make deploy-config` → `make deploy` | [zero-touch-deploy.md](ops/zero-touch-deploy.md) |
| **Single-host** | 1 servidor com IP público, controlo total | `bash deploy/deploy.sh` | [§5](#5-cenário-a--single-host-systemd--nginx) |
| **Docker Compose** | Tudo em contentores, 1 host | `docker compose -f docker-compose.yml -f deploy/docker-compose.prod.yml up -d` | [runbook §1.2](ops/platform-engineering.md) |
| **Kubernetes** | HA, zero-downtime, escala | `make prod DOMAIN=meet.example.com` | [§6](#6-cenário-b--kubernetes) |
| **Stage local (kind)** | Demo/QA antes de produção | `make image-push && make stage` | [runbook §5.2](ops/platform-engineering.md) |
| **Demo com Odoo** | Apresentação da integração | `bash deploy/demo-kaeso.sh up` | [§7](#7-integração-odoo) |

Se hesitas: **zero-touch**. Faz o que as secções 5 e 6 fazem à mão.

### Edições e alvos de entrega

Um só binário, três perfis ([ADR-0006 §2](adr/0006-backend-enterprise-contextos-edicoes-e-entrega.md)).
A edição fixa os defaults (`DELONIX_EDITION`, `REGISTRATION_MODE`, `TENANCY_MODE`);
o alvo decide o manifesto.

| Edição | Alvo | Manifesto | Aplica-se com | Validado como |
|---|---|---|---|---|
| saas | Kubernetes | [`deploy/k8s-overlays/saas`](../deploy/k8s-overlays/saas/kustomization.yaml) | `kubectl apply -k` | `bash scripts/check-k8s-render.sh`: render + portas internas fora do ingress + ADR-0001 + deriva do HPA. **Sem** `kubectl apply --dry-run` (precisa de API server) |
| enterprise | Kubernetes | [`deploy/k8s-overlays/enterprise`](../deploy/k8s-overlays/enterprise/kustomization.yaml) | `kubectl apply -k` | idem |
| enterprise | um host, `delonix-runtime` | [`deploy/delonix/meet-stack.yaml`](../deploy/delonix/meet-stack.yaml) | `delonix apply -f` | `delonix manifest validate --strict`, `delonix plan`, `delonix apply --dry-run` |
| personal | um host, `delonix-runtime` | [`deploy/delonix/meet-stack-personal.yaml`](../deploy/delonix/meet-stack-personal.yaml) | `delonix apply -f` | idem |
| saas | PaaS NgolaCloud | [`deploy/delonix/meet-application.yaml`](../deploy/delonix/meet-application.yaml) | `delonixctl apply -f` | parse + `validate` + `expand` contra o `delonix-orchestrator` de `origin/main`. **Não aplica hoje:** o PaaS não injecta `env.from_secret` ([detalhe](../deploy/delonix/README.md#o-que-ainda-não-fecha--ler-antes-de-aplicar)) |
| todas | Kubernetes, sem edição | [`deploy/k8s`](../deploy/k8s/kustomization.yaml) (base) | `make stage` / `make prod` | inalterado: `check-room-affinity.sh` |

Nenhum destes foi aplicado num cluster, host ou PaaS vivo no momento em que a
tabela foi escrita (2026-09-16). Os overlays vivem em `deploy/k8s-overlays/` e
não em `deploy/k8s/overlays/`: o kustomize recusa um overlay dentro da própria
base.

O que muda entre edições no Kubernetes, além das três variáveis:

| | base (`deploy/k8s`) | overlay saas | overlay enterprise |
|---|---|---|---|
| Réplicas | 3 | 3 + HPA 2–8 | 1 |
| Migrações | no arranque | `Job` `delonix-server-migrate` (`args: [migrate]`), `DELONIX_MIGRATE=0` | no arranque (`DELONIX_MIGRATE=1`) |
| Redis | do ConfigMap | obrigatório (`configMapKeyRef`, `optional: false`) | opcional |
| Listener interno `:8181` e gRPC `:9180` | não | Service `delonix-server-internal` (ClusterIP, sem ingress), NetworkPolicy, mTLS por cert-manager | idem |
| `LOG_FORMAT` | omissão (text) | json | json |
| `startupProbe`, rootfs só-de-leitura | não | sim | sim |

### O que é preciso saber sobre a arquitectura

```
                     HTTPS 443                      proxy loopback
   Browser  ───────────────────────►  Nginx  ────────────────────►  delonix-server
   (câmara/mic exigem                 TLS, CSP,   /api  /ws  /rtc        :8180
    contexto seguro)                  SPA estática      │                  │
                                                        │                  ▼
   Media WebRTC (SRTP/DTLS) ───────────────────────────┴──► coturn   Postgres · Redis
```

Um só executável serve API, autenticação, sinalização, SFU e gravação. As
migrações correm sozinhas no arranque. O estado que importa vive em três
sítios: **Postgres** (tudo), **disco de gravações**, e **Redis** (efémero:
presença e pub/sub entre nós).

---

## 2. Pré-requisitos

| Componente | Versão | Para quê |
|---|---|---|
| Rust | 1.80+ | compilar o backend |
| Node | 20+ | compilar a SPA |
| Docker/Podman ou `delonix` | recente | Postgres, Redis, coturn |
| Nginx | 1.18+ | TLS + proxy + SPA |
| Domínio + DNS | — | ex. `meet.example.com` → IP do servidor |
| Certificado TLS | — | Let's Encrypt (público) ou mkcert (interno) |

**Dimensionamento** (ponto de partida, ver [runbook](ops/platform-engineering.md) para
o cálculo a sério): 4 vCPU / 8 GB serve ~50 participantes em simultâneo. O SFU é
CPU-bound no fan-out RTP; a gravação server-side acrescenta ffmpeg por sala.

> **Contexto seguro é obrigatório.** `getUserMedia` só funciona em HTTPS ou em
> `localhost`. Não há como servir isto em HTTP por IP e ter câmara.

---

## 3. Configuração — todas as variáveis

O servidor é **fail-closed**: sem segredos fortes faz *panic* no arranque, em vez
de subir inseguro. `DELONIX_ALLOW_INSECURE=1` aceita os defaults de dev e **nunca**
deve existir em produção.

```bash
sudo install -d -m 750 /etc/delonix
sudo cp deploy/delonix.env.example /etc/delonix/delonix.env
sudo chmod 600 /etc/delonix/delonix.env

openssl rand -hex 48   # → JWT_SECRET  (mínimo 32 bytes)
openssl rand -hex 32   # → TURN_SECRET (igual ao --static-auth-secret do coturn)
openssl rand -hex 24   # → password do Postgres
```

### Obrigatórias

| Variável | Descrição |
|---|---|
| `DATABASE_URL` | `postgres://delonix:<password>@localhost:5435/delonix_meet` |
| `JWT_SECRET` | ≥ 32 bytes. **Trocá-la invalida todas as sessões.** |
| `DATA_ENCRYPTION_KEYS` | Chaves que cifram os segredos guardados na base (segredos de integração, chaves de emissão, credenciais de tronco). `kid:base64` de 32 bytes: `echo "k1:$(openssl rand -base64 32)"`; várias separadas por vírgula para rodar (a primeira cifra, todas decifram). **Sem ela o servidor não arranca** (desde 2026-10-04, R285; antes arrancava e cada escrita de um segredo dava `422`). Perdê-la é perder todos os segredos que cifrou — guarda-se FORA da base e nunca se regenera. |
| `TURN_HOST` | `turn.meet.example.com:3478` — host **alcançável pelos clientes** |
| `TURN_HOST_BY_HOST` | Opcional. `site=turn:porta` separados por vírgulas (`meet.example.ao=turn.example.ao:3478`): quem entra por esse site recebe esse nome de TURN; os outros, o `TURN_HOST`. Um nome por pessoa — dois URLs para o mesmo relay são duas alocações por browser |
| `TURN_SECRET` | ≥ 16 bytes, **idêntico** ao `--static-auth-secret` do coturn |

### Rede e serviço

| Variável | Default | Descrição |
|---|---|---|
| `BIND_ADDR` | `0.0.0.0:8180` | em single-host usar `127.0.0.1:8180` (só o nginx entra) |
| `CORS_ORIGINS` | vazio | vazio = same-origin. Só preencher se a SPA vier de outra origem |
| `COOKIE_INSECURE` | — | `1` só em HTTP puro. Em produção **não definir** |
| `RECORDINGS_DIR` | `recordings` | disco com espaço; entra nos backups |
| `REDIS_URL` | — | sem isto = single-node. Obrigatório para multi-réplica |
| `SFU_EXTERNAL_IP` | — | IP que o SFU anuncia nos candidatos ICE (NAT 1:1) |
| `FORCE_TURN_RELAY` | — | `1` força relay-only. **Necessário em Kubernetes** ([§4](#4-a-rede-de-media-a-parte-que-mais-falha)) |

### Integrações

| Variável | Descrição |
|---|---|
| `PROVISIONING_SECRET` | Autoriza `POST /api/operator/v1/organizations`. Vazio = endpoint desligado |
| `PLATFORM_ADMIN_USER_IDS` | UUIDs (separados por vírgula) dos administradores da PLATAFORMA — os únicos que leem e alteram o armazenamento das gravações (`/api/operator/v1/storage*`). Vazio = ninguém (fail-closed). UUID e não email, porque o registo não verifica emails. Obter com `SELECT id FROM users WHERE email = '…'` depois de a conta existir. Um valor que não seja UUID impede o arranque |
| `PLATFORM_ODOO_URL` / `PLATFORM_ODOO_DB` | Login com conta Odoo ([§7](#7-integração-odoo)). Vazias = desligado |
| `TTS_URL` | O `tts-server` in-cluster (dobragem ao vivo, ADR-0030). Vazio = dobragem **desligada**, fail-closed: sem voz não se oferece a língua, em vez de a oferecer e calar. A imagem é **GPL-3.0** e vive à parte por isso (`tts-server/LICENCAS.md`); a voz é `pt_PT-tugão`, presa por revisão e SHA-256, e o produto diz que é de **Portugal** |
| `EMBED_ORIGINS` | Origens que podem mostrar a sala em `/embed` dentro da sua página ([ADR-0033](adr/0033-a-sala-embebida-entra-por-bilhete.md)), exactas e separadas por vírgula: `https://360.exemplo.ao`. **Vazio (omissão) = ninguém embebe e nenhum bilhete se emite.** Só `https` (ou a própria máquina); uma origem mal escrita não deixa o servidor arrancar. Se quem serve a web é o nginx, a mesma lista vai no `frame-ancestors` da `location = /embed` (no Ansible, a variável `embed_origins`) |
| `OUTBOUND_ALLOW_HOSTS` | Hosts isentos da guarda anti-SSRF para URLs escritos por clientes (webhooks, `odoo_url` da organização, emissor OIDC), por nome exacto — nunca redes. Necessário para um Odoo ou IdP on-prem em rede privada. O host de `PLATFORM_ODOO_URL` entra sozinho. Os destinos do operador (WebDAV, `OLLAMA_URL`) não precisam: alcançam a rede privada, só os metadados da cloud (link-local) ficam recusados |
| `TRUSTED_PROXY_HOPS` | Quantos proxies de confiança há entre o cliente e o servidor (default `1`, de 1 a 8). Diz qual entrada do `X-Forwarded-For` é o endereço do cliente: a n-ésima a contar do fim, que é a que o proxy de fora escreveu — o que está à esquerda veio do cliente e pode ser forjado. `1` serve o compose, o chart e os manifestos deste repo (ingress ou Nginx directamente à frente do servidor). Só se sobe quando há um segundo proxy que ACRESCENTA ao cabeçalho (por exemplo um balanceador L7 à frente do ingress). Errar para menos faz todos os clientes partilharem o limite por IP; errar para mais devolve a escolha da chave ao cliente |
| `OLLAMA_URL` | LLM local para atas e legendas. Vazio = MoM por regras (fail-open). Tem de estar na rede privada ou em `AI_HOSTS`: com outro endereço, ou com um modelo `…-cloud`, o servidor não arranca |
| `AI_HOSTS` | Servidores de IA desta instalação com nome público, separados por vírgula, para `OLLAMA_URL` e `TTS_URL`. Nome exacto. Nunca o de um fornecedor externo: recebe o que se diz nas reuniões |
| `OLLAMA_MODEL_SUMMARY` / `OLLAMA_MODEL_TRANSLATE` | modelos (ex. `qwen2.5:7b` / `qwen2.5:1.5b`) |
| `VOICE_INTERNAL_SECRET` | Segredo da API interna de IVR (PSTN), cabeçalho `X-Voice-Secret`. Vazio, com menos de 32 caracteres, ou igual a um valor que já esteve no repositório (`BURNED_VOICE_SECRETS` em `server/src/config.rs`) = `/api/voice/ivr/*` responde **503** com a razão e o arranque avisa; o resto do servidor corre. Com `DELONIX_ALLOW_INSECURE=1` aceita-se qualquer valor não vazio. Gerar com `openssl rand -hex 32`. Em Kubernetes vem do Secret `delonix-voice` ([§6](#6-cenário-b--kubernetes)), nunca de `01-config.yaml` (R154) |
| `PUSH_WAIT_SECS` | ADR-0023: quantos segundos uma chamada que o **servidor** origina (ligar a partir da sala) para um ramal sem registo espera que o aparelho acorde por push e se registe (0 a 60). **0 = desligado (por omissão):** liga já, como antes. É a contraparte, para as chamadas do servidor, do `DELONIX_PUSH_WAIT_SECS` do FreeSWITCH (`voice/README.md`), que só vê as chamadas que passam pelo seu dialplan. Sem aparelhos registados, ou com o ramal já registado, não espera |
| `PUSH_LAB_URL` | **Só laboratório e testes** (ADR-0023): URL a que o servidor entrega o pedido de «acordar» de um aparelho registado com o fornecedor `lab`, atrás da guarda de saída (`OUTBOUND_ALLOW_HOSTS` para um host interno). **Ausente = o fornecedor `lab` não acorda ninguém.** FCM e APNs ainda não existem: um aparelho `fcm` ou `apns_voip` aceita-se no registo mas não é acordado |
| `PUSH_DELONIX_URL` + `PUSH_DELONIX_KEY` | URL base do serviço **delonix-push** (open source) e a chave de servidor `dpk_…` do projecto (**segredo**), para os aparelhos registados com o fornecedor `delonix` (o token é o `device_id` do serviço). Atrás da guarda de saída (`OUTBOUND_ALLOW_HOSTS` para um host interno). **Qualquer um ausente = o fornecedor `delonix` não acorda ninguém** |
| `WEB_PUSH_VAPID_PRIVATE_KEY` + `WEB_PUSH_SUBJECT` | **Web Push para o browser** (A-03, ADR-0032): o toque de uma reunião chega a quem tem a aplicação fechada. A chave é o escalar privado P-256 da instalação em base64url (**segredo**; gerar com `openssl ecparam -name prime256v1 -genkey -noout \| openssl ec -outform DER \| tail -c +8 \| head -c 32 \| basenc --base64url \| tr -d '=\n'`, que dá 43 caracteres — o DER começa com 7 bytes de cabeçalho, `30 77 02 01 01 04 20`, e a seguir vêm os 32 do escalar); o contacto é `mailto:…` ou `https://…` (RFC 8292). **Qualquer um ausente = desligado**, e o ecrã não o oferece. Ligá-lo abre uma saída para os serviços de push da Google, da Mozilla, da Microsoft e da Apple: o aviso vai cifrado de ponta a ponta e não leva o assunto da reunião, mas esses serviços vêem que houve um aviso, para que browser e quando. Uma chave mal colada faz o servidor recusar arrancar |
| `PHONE_BRIDGE_SIP_BIND` | Ponte telefone↔sala ([ADR-0010](adr/0010-ponte-telefone-sala.md)): onde o UA SIP escuta, `host:porta` UDP (ex. `0.0.0.0:5080`). **Ausente = ponte desligada** e o dial-in cai na conferência local do FreeSWITCH, sem regressão. É a única variável que a liga |
| `PHONE_BRIDGE_FREESWITCH_IPS` | IPs **ou nomes** (resolvidos a cada `PHONE_BRIDGE_RESOLVE_SECS`; só privados, nunca loopback) dos FreeSWITCH autorizados a mandar `INVITE` e RTP, separados por vírgulas. **Fail-closed: vazia, o UA nem arranca** — um UA que aceitasse qualquer origem é uma porta para dentro das salas. Aceita-se ainda o antigo `PSTN_BRIDGE_FREESWITCH_IP` (um só IP) |
| `PHONE_BRIDGE_SIP_ADVERTISE` | O que o control plane devolve ao IVR no `sip_uri` (`host:porta`), quando o endereço alcançável de fora não é o do bind — NAT, `hostPort` em K8s. Por omissão, `PSTN_BRIDGE_HOST`/`SFU_EXTERNAL_IP` com a porta do bind |
| `PHONE_BRIDGE_RTP_IP` / `PHONE_BRIDGE_RTP_MIN` / `PHONE_BRIDGE_RTP_MAX` | IP que vai no SDP e faixa de portas RTP das pernas. Sem a faixa, portas efémeras do SO — que uma firewall entre o FreeSWITCH e o servidor não consegue abrir |
| `PHONE_BRIDGE_WIDEBAND` | `1` (por omissão) faz a perna da ponte negociar Opus: a voz de um softphone chega à sala sem passar por 8 kHz e a sala volta-lhe a 16 kHz (ADR-0018). `0` repõe G.711 nos dois sentidos. |

---

## 4. A rede de media (a parte que mais falha)

Quase todas as avarias de "entrou mas não vejo ninguém" são aqui. Duas regras:

**1. O `TURN_HOST` tem de ser alcançável pelo cliente, não pelo servidor.** Um
`localhost:3478` funciona nos testes do próprio host e falha para todos os outros.

**2. Portas UDP abertas.** O relay do coturn usa uma gama (`--min-port`/`--max-port`,
por omissão 49160–49200 no compose de dev). Fechada a gama, o ICE liga e a imagem
fica preta.

| Porta | Protocolo | Para quê |
|---|---|---|
| 443 | TCP | HTTPS + WebSocket |
| 3478 | UDP+TCP | STUN/TURN |
| 5349 | TCP | TURN sobre TLS — **necessário atrás de firewall corporativa** |
| 49160–49200 | UDP | relay de media (ajustar à concorrência esperada) |

**Em Kubernetes, `FORCE_TURN_RELAY=1` não é opcional:** o IP do pod (`10.244.x`) é
inalcançável de fora e os *host candidates* do SFU não transportam media. Sem
relay-only o ICE "liga" por um par que passa o check e fica preto.

**Multi-réplica exige afinidade por sala.** O SFU é in-memory por pod: todos os
participantes de uma sala têm de cair no **mesmo** pod. O cliente envia
`/ws?...&room=CODE` e o ingress faz `upstream-hash-by: $arg_room` — e o `/ws`
precisa de um **Service dedicado**, senão o ingress funde os backends e descarta
o hash. Ver [ADR-0001](adr/0001-room-shard-affinity.md).

---

## 5. Cenário A — Single-host (systemd + nginx)

### 5.1 Infraestrutura

```bash
set -a; source /etc/delonix/delonix.env
export POSTGRES_PASSWORD='<a mesma do DATABASE_URL>'
export TURN_REALM='meet.example.com'
set +a

docker compose -f docker-compose.yml -f deploy/docker-compose.prod.yml up -d --wait
```

O override de produção publica Postgres e Redis **só no loopback** e lê os
segredos do ambiente.

### 5.2 TLS

```bash
# Público
sudo certbot certonly --nginx -d meet.example.com

# Rede interna
mkcert -install
mkcert -cert-file delonix.crt -key-file delonix.key \
       meet.example.com localhost 127.0.0.1 $(hostname -I)
sudo install -d /etc/ssl/delonix
sudo cp delonix.crt /etc/ssl/delonix/fullchain.pem
sudo cp delonix.key /etc/ssl/delonix/privkey.pem
# Nos outros dispositivos, instalar o CA: $(mkcert -CAROOT)/rootCA.pem
```

### 5.3 Nginx

[`deploy/nginx-delonix.conf`](../deploy/nginx-delonix.conf) já traz HSTS, CSP (com
`worker-src blob:`, que o E2EE precisa), `client_max_body_size` por rota (1 MB
global, 512 MB só no upload de gravações), upgrade de WebSocket e **`access_log off`
em `/ws|/rtc`** — sem isso, os JWT que viajam em `?token=` ficavam no log.

```bash
sudo cp deploy/nginx-delonix.conf /etc/nginx/sites-available/delonix.conf
# Ajustar: server_name e ssl_certificate*
sudo ln -sf /etc/nginx/sites-available/delonix.conf /etc/nginx/sites-enabled/
sudo nginx -t && sudo systemctl reload nginx
```

### 5.4 Serviço + deploy

O backend corre em systemd `--user`, com `EnvironmentFile=/etc/delonix/delonix.env`
e **sem** `DELONIX_ALLOW_INSECURE`.

```bash
systemctl --user enable delonix-server
loginctl enable-linger "$USER"    # arranca no boot, sem sessão iniciada
bash deploy/deploy.sh             # build + migrações + restart + smoke
```

Opções úteis: `--skip-tests` (build sem testes), `--skip-build` (só reinicia).

---

## 6. Cenário B — Kubernetes

```bash
make prod DOMAIN=meet.example.com     # Ansible + Helm + manifestos + Let's Encrypt
```

Publicar código novo:

```bash
make image-push                        # build versionado + load + pin da tag
```

> **Nunca confiar no `:latest`.** `make image-push` gera tags versionadas
> (`git describe`) e fixa-as nos Deployments. Um `kubectl apply -f 02-server.yaml`
> avulso repõe `:latest` — que pode estar obsoleto no nó — e reintroduz a versão
> antiga em silêncio. A seguir a um apply manual, correr sempre `make pin`.

**Segredo da voz (R154).** O `VOICE_INTERNAL_SECRET` vive num Secret próprio,
`delonix-voice`, que o `02-server.yaml` lê por `secretKeyRef` e que **não está em
nenhum ficheiro do repositório**. O `make stage`/`make prod` criam-no aleatório se
não existir (`make voice-secret-k8s`); o Ansible (`k8s_app`) cria-o a partir do
`voice_secret` gerado em `deploy/ansible/.secrets/`. Quem aplica os manifestos à mão
ou por kustomize cria-o antes:

```bash
kubectl -n ngolacloud-meet create secret generic delonix-voice \
  --from-literal=VOICE_INTERNAL_SECRET="$(openssl rand -hex 32)"
```

Sem ele o servidor arranca e só as rotas de IVR dão `503`. O mesmo valor tem de ir
para a camada de media (FreeSWITCH, `voice/README.md`).

**TLS na sinalização dos ramais (ADR-0009).** Sem TLS, as chaves do SRTP (SDES) vão em claro no SDP.
O perfil dos ramais do FreeSWITCH liga o TLS com variáveis **do FreeSWITCH** (não do servidor), descritas em
`voice/README.md` (secção «TLS nos ramais»). O servidor tem de mandar o telefone para lá:
`VOICE_RAMAIS_PUBLIC_TRANSPORT=tls` e `VOICE_RAMAIS_PUBLIC_PORT` igual à porta TLS, senão o QR do Linphone
continua a apontar para o UDP. No compose do laboratório em modo LAN (`make compose-up LAN_IP=…`) está tudo
ligado, com o certificado da borda; o helm e o cluster local **não** estão (continuam em UDP).

**Um cluster que já tenha sido instalado com o `01-config.yaml` antigo tem o valor
publicado `voice-internal-secret-for-pstn` dentro do `delonix-secrets`** — o
`kubectl apply` não apaga uma chave que saiu do `stringData`. O servidor recusa esse
valor (503), mas a chave deve sair e o segredo tem de ser rodado:

```bash
kubectl -n ngolacloud-meet patch secret delonix-secrets --type=json \
  -p='[{"op":"remove","path":"/data/VOICE_INTERNAL_SECRET"}]'
make voice-secret-k8s                                   # cria o delonix-voice novo
kubectl -n ngolacloud-meet rollout restart deploy/delonix-server
```

**Os segredos da aplicação (`delonix-secrets`) também saíram do repositório
(2026-10-04, R284).** O `JWT_SECRET`, o `TURN_SECRET`, o `PROVISIONING_SECRET` e a
password do Postgres estiveram escritos em `deploy/k8s/01-config.yaml` e em
`deploy/k8s/helm-values/`, num repositório público. Estão queimados: com o
`JWT_SECRET` assina-se a sessão de qualquer conta. O servidor **recusa arrancar**
com os três primeiros e avisa no arranque se o `DATABASE_URL` trouxer a password
publicada.

O Secret passa a nascer do `.env` desta máquina (`make bootstrap` gera-o, aleatório),
por `scripts/k8s-app-secrets.sh` — é o que o `make stage`, o `make prod` e o
`make cluster` correm. Quem aplica os manifestos à mão cria-o antes:

```bash
make bootstrap                                   # .env com segredos novos (idempotente)
bash scripts/k8s-app-secrets.sh <host-do-postgres-no-cluster>
```

**Um cluster instalado com o `01-config.yaml` antigo tem de ser rodado**, e isto não
é opcional — a imagem nova não arranca com os valores antigos:

1. `make bootstrap` (se a máquina ainda não tem `.env`) e
   `bash scripts/k8s-app-secrets.sh <host>`: o `JWT_SECRET` novo **desliga todas as
   sessões**, que é o que se quer depois de uma chave publicada.
2. O coturn lê o `TURN_SECRET` do mesmo Secret:
   `kubectl -n ngolacloud-meet rollout restart deploy/delonix-coturn deploy/delonix-server`.
3. A password do Postgres **não muda sozinha**: o chart da Bitnami só a define quando
   cria o volume. Num cluster de ensaio, apaga-se o volume e reinstala-se; num
   cluster com dados, `ALTER USER delonix PASSWORD '…'` com a do `.env`, e só depois
   o passo 1. Enquanto a base tiver a password publicada, o servidor avisa no arranque.

Pontos que exigem atenção: `FORCE_TURN_RELAY=1`, o Service dedicado para `/ws`
com afinidade por sala ([§4](#4-a-rede-de-media-a-parte-que-mais-falha)), e
**RWX** para o PVC de gravações em multi-nó (RWO só funciona em nó único).
Detalhe em [deploy/k8s/README.md](../deploy/k8s/README.md) e no
[runbook §5.3](ops/platform-engineering.md).

Com edição (saas ou enterprise), aplicar o overlay em vez da base — ver
[Edições e alvos de entrega](#edições-e-alvos-de-entrega):

```bash
bash scripts/check-k8s-render.sh               # render + fronteiras, sem cluster
kubectl apply -k deploy/k8s-overlays/saas
kubectl -n ngolacloud-meet wait --for=condition=complete job/delonix-server-migrate --timeout=10m
```

O overlay pressupõe o cert-manager instalado (emite o mTLS do gRPC) e um
namespace `monitoring` para o scrape do `:8181/metrics`. Com o FreeSWITCH fora
do cluster, a NetworkPolicy precisa de uma regra `ipBlock` para o IP dele.

### Dobragem ao vivo (ADR-0030)

Desligada por omissão. Precisa de duas peças no cluster: o **Ollama**, que
traduz a frase, e o **`delonix-tts`**, que a diz. Há uma voz só, de português de
**Portugal**.

1. Construir a imagem e publicá-la no registo da instalação. Não sai do `make image`:

   ```bash
   BUILD_TTS=1 deploy/build-images.sh --push <registo> <tag>
   ```

   É **GPL-3.0-or-later**. Publicá-la é distribuí-la; a fonte do Piper já vai
   dentro, em `/usr/share/piper-src` (`tts-server/LICENCAS.md`). A mesma linha
   constrói e publica também o servidor e a web.

2. Ligar.

   **Chart Helm (produção)** — juntar ao `helm upgrade`:

   ```bash
   --set tts.enabled=true \
   --set tts.image.repository=<registo>/delonix-tts \
   --set tts.image.tag=<tag>
   ```

   O `TTS_URL` é derivado e os pods do servidor reiniciam sozinhos. O chart
   recusa `tts.enabled` sem `ollama.enabled` (ou sem um `OLLAMA_URL` em
   `server.config`).

   **Kustomize** — na kustomization do ambiente:

   ```yaml
   components:
     - ../components/tts
   images:
     - name: delonix-tts
       newName: <registo>/delonix-tts
       newTag: <tag>
   ```

   Aqui o servidor não reinicia sozinho quando o ConfigMap muda:

   ```bash
   kubectl -n ngolacloud-meet rollout restart deploy/delonix-server
   ```

3. Confirmar que o serviço responde:

   ```bash
   kubectl -n ngolacloud-meet rollout status deploy/delonix-tts
   kubectl -n ngolacloud-meet exec deploy/delonix-tts -- curl -s localhost:8000/health
   ```

   O `/health` diz que o serviço está de pé, não que o servidor lhe chega: isso
   prova-se numa sala, a ligar a dobragem e a ouvi-la.

O `JWT_SECRET` vem do Secret da aplicação: o servidor assina com ele cada pedido,
e sem ele o serviço recusa todos. Depois de rodar o segredo, reiniciar também o
`delonix-tts`. A NetworkPolicy `delonix-tts` só deixa entrar os pods do servidor
e não deixa sair nada — mas só vale num cluster cujo CNI aplique NetworkPolicy.

Recursos por omissão: 250m / 512Mi de requests e 2 CPU / 1Gi de limits, sem GPU.
A síntese leva cerca de um terço da duração da fala com esses 2 CPU (medido em
arm64), e a primeira frase depois do arranque uns 2 s a mais. Em produção cabem
na quota do namespace tal como está.

Para desligar: `--set tts.enabled=false`, ou tirar o componente e apagar o
Deployment, o Service e a NetworkPolicy `delonix-tts` (um `kubectl apply` não
apaga o que saiu).

---

## 7. Integração Odoo

Duas capacidades independentes. Podes ligar uma sem a outra.

### 7.1 Login com conta Odoo

Quem tem conta no Odoo entra no Meet com as **mesmas credenciais**. No primeiro
login: a organização é criada a partir da **empresa** do utilizador, ele entra
como membro (admin, se for admin no Odoo), e **todos os utilizadores internos
activos** dessa empresa são sincronizados em segundo plano.

```bash
PLATFORM_ODOO_URL=https://erp.empresa.com
PLATFORM_ODOO_DB=empresa_prod
```

Reiniciar o servidor. É tudo — não há mais nada a configurar. A configuração
por-organização (URL, BD, `odoo_enabled`) fica preenchida pelo próprio login e é
depois editável em **Análises → Integração Odoo**.

É configuração de **plataforma** e não de organização porque, no primeiro login,
ainda não existe organização nenhuma onde a guardar — é precisamente a org que
está a nascer.

**Limites a conhecer antes de vender isto:**

- **Uma instância Odoo por plataforma.** Várias empresas com Odoos diferentes
  exigiriam resolver o Odoo pelo domínio de email — não implementado.
- **Qualquer conta válida nesse Odoo entra no Meet.** Desactivar o utilizador no
  Odoo corta-lhe o acesso no login seguinte (o Odoo é a fonte de verdade e uma
  password revogada é rejeitada mesmo com hash local válido), mas uma sessão já
  aberta dura até o token expirar.
- Se o Odoo estiver em baixo, quem **já** entrou uma vez continua a entrar pelo
  hash Argon2 em cache; quem nunca entrou, não.

### 7.2 Calendário: reuniões criadas a partir do Odoo

O módulo `nk_delonix_meet` cria a reunião no Delonix quando se gera o link de
videochamada num evento de calendário.

1. **No Delonix:** definir `PROVISIONING_SECRET` e reiniciar.
2. **No Odoo:** Definições → Delonix Meet → URL base + segredo de provisionamento
   → **Provisionar**. Isso cria a organização e guarda a chave `dlx_...`.
3. Se o Odoo estiver em rede privada (o login por conta Odoo e o webhook de aceleração das atas saem do servidor para ele),
   acrescentar o host a `OUTBOUND_ALLOW_HOSTS`.

A API usada é `POST /api/v1/meetings` — que cria uma **reunião** (anfitrião +
convidados), não uma sala solta. A distinção importa: uma sala criada por
`/api/v1/rooms` fica com o utilizador de serviço como dono, e como esse nunca
faz login, **ninguém consegue ser admitido**. Ver
[api-contract.md](reference/api-contract.md).

### 7.3 Demo local

`bash deploy/demo-kaeso.sh up` sobe a stack completa (Postgres + servidor +
nginx) numa rede de contentores partilhada com o Odoo. O script imprime as URLs
e resolve sozinho o IP do upstream do nginx.

---

## 8. Verificação e go-live

```bash
# O serviço subiu? (se paniquiou, faltam segredos fortes)
systemctl --user status delonix-server

# Saúde e cabeçalhos de segurança
curl -sI https://meet.example.com/ | grep -iE 'strict-transport|content-security|x-frame'
curl -s  https://meet.example.com/api/status
```

**Fluxo E2E manual** — é o único que prova a media: abrir o site em **dois
dispositivos diferentes** (não duas abas), criar reunião num, entrar pelo link no
outro, confirmar vídeo **e** áudio nos dois sentidos, partilhar ecrã, gravar.

### Checklist de segurança

- [ ] `JWT_SECRET`/`TURN_SECRET`/`DATABASE_URL` fortes; `DELONIX_ALLOW_INSECURE` **ausente**
- [ ] `TURN_SECRET` do backend == `--static-auth-secret` do coturn
- [ ] Se há dial-in PSTN: `VOICE_INTERNAL_SECRET` aleatório (≥32), fora do repositório, igual no FreeSWITCH; `POST /api/voice/ivr/validate` sem cabeçalho dá `401` e não `503` (R154)
- [ ] `nginx -t` OK; HSTS/CSP/X-Frame-Options/nosniff/Referrer-Policy presentes
- [ ] Cookie de refresh `Secure` (site em HTTPS); `COOKIE_INSECURE` não definido
- [ ] Postgres/Redis só no loopback; password do Postgres trocada
- [ ] `client_max_body_size` grande **só** na rota de upload de gravações
- [ ] `access_log off` em `/ws|/rtc` (não gravar tokens)
- [ ] Backups de Postgres + `RECORDINGS_DIR` agendados **e testados a restaurar**
- [ ] Retenção de gravações configurada por org, se aplicável
- [ ] Se o login por Odoo está ligado: confirmado que só utilizadores esperados entram

Já garantido em código: isolamento multi-tenant em todos os endpoints + RLS
backstop fail-closed, SSRF bloqueada nos webhooks, rate-limit (por conta no login,
por IP com XFF, token-bucket no WS), limites de corpo por rota, chaves de API de
256 bits guardadas como SHA-256.

### Go-live

**Véspera:** DNS a apontar · TLS emitido e testado · `/etc/delonix/delonix.env`
completo · infra healthy · `nginx -t` OK · `enable-linger` activo · `deploy.sh`
verde · smoke test com 2 dispositivos · **backup inicial tirado**.

**No dia:** `deploy.sh` na tag de release · checklist de segurança toda ✓ ·
acompanhar `journalctl --user -u delonix-server -f` na primeira hora.

---

## 9. Operação

| Tarefa | Como |
|---|---|
| Logs | `journalctl --user -u delonix-server -f` · nginx em `/var/log/nginx/` |
| Métricas | `/metrics` (Prometheus). Restringir por NetworkPolicy/ingress interno |
| Publicar código | `bash deploy/deploy.sh` · K8s: `make image-push` |
| Migrações | Automáticas no arranque. Depois de uma migração nova, **rebuild antes do restart** |
| Backup | `pg_dump "$DATABASE_URL" \| gzip > /var/backups/delonix-$(date +%F).sql.gz` + `RECORDINGS_DIR` |
| Rollback | Guardar a build anterior (`target/release` + `dist/`); `git checkout <tag>` + `deploy.sh`. **As migrações são aditivas — reverter esquema é manual** |
| Rotação de `JWT_SECRET` | Invalida **todas** as sessões (toda a gente re-login) |
| Rotação de `TURN_SECRET` | Tem de mudar no backend **e** no coturn ao mesmo tempo |

---

## 10. Diagnóstico de avarias

| Sintoma | Causa provável | Verificação |
|---|---|---|
| Servidor não arranca, *panic* imediato | Segredo fraco/ausente (fail-closed) | `journalctl` diz qual variável |
| Câmara/mic não pedem permissão | Sem contexto seguro | Só HTTPS ou `localhost` |
| Entra na sala, imagem preta | Media não passa | `TURN_HOST` alcançável? UDP aberto? Em K8s, `FORCE_TURN_RELAY=1`? |
| Media só num sentido, multi-réplica | Sem afinidade por sala | `curl .../ws?room=X` repetido → sempre o mesmo pod? Service dedicado para `/ws`? |
| 502 no `/api` | Backend em baixo ou upstream errado | `curl 127.0.0.1:8180/health`; num container, confirmar o IP do upstream |
| Login por Odoo devolve 401 | Odoo inacessível, ou credenciais | Logs: `login por conta Odoo indisponível` distingue os dois casos |
| Botão "SSO empresarial" dá 404 | OIDC não configurado — **não é** o login por Odoo | O login por Odoo é o formulário email+password ([§7.1](#71-login-com-conta-odoo)) |
| Gravação corrompida | Codec não-VP8/Opus | O recorder exclui a track e regista `error!` |
| Estilos "perdidos" após deploy K8s | Imagem `:latest` obsoleta no nó | `make pin IMAGE_TAG=<tag>` |

Regressões conhecidas e o que **não** reintroduzir: [regressions.md](reference/regressions.md).

---

**Ver também:** [Runbook DevOps/SRE](ops/platform-engineering.md) (dimensionamento,
SLO, incidentes) · [Zero-touch](ops/zero-touch-deploy.md) · [Kubernetes](../deploy/k8s/README.md)
