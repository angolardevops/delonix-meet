# Avaliação do Delonix Meet — o que funciona, o que falta para o Teams, e a escala

**Medida a 2026-12-27** na `develop` em `e56150f`. Actualiza a [paridade de 2026-10-21](paridade-medida-2026-10-21.md)
e o [levantamento de 2026-10-13](levantamento-2026-10-13-concorrencia-escala-stack.md), que continuam a ser a prova detalhada.

## Em resumo

1. **Para reuniões pequenas e médias, o produto está perto do Teams** e tem coisas que o Teams não tem: instala-se em casa do cliente, a IA corre localmente, e o telefone e o estúdio de emissão vêm no mesmo produto.
2. **Não atende milhares de chamadas ao mesmo tempo.** A produção está configurada para cerca de 300 participantes nos servidores de media, e o relay de media (TURN) baixa isso para cerca de 150.
3. **Uma sala de 40 com browsers reais ainda falha**: faltam 8 a 15 % dos vídeos (`B-12`). É o defeito mais urgente.
4. **A emissão ao vivo já tem link próprio**, ao mesmo tempo que o YouTube e os outros (secção 4). Falta-lhe a cache para muitos espectadores.
5. Para vender a grandes empresas faltam sobretudo calendário Outlook/Google, SAML, retenção legal, canais de equipa e uma aplicação móvel de reuniões.

## 1. O que já funciona

«Provado» quer dizer que há testes ou medições no repositório. A bateria do frontend correu hoje: 1478 testes, todos verdes.

| Área | O que há | Limite conhecido |
|---|---|---|
| Reunião | vídeo, áudio, ecrã, simulcast, sala de espera, salas de grupo, reacções, mão, sondagens, quiz, companion | ecrã a 5–15 imagens por segundo |
| Convidados | entrada sem conta, convite por email com calendário | passam sempre pela sala de espera |
| Segurança | cifra ponta a ponta, MFA, passkeys, OIDC, SCIM, auditoria encadeada, DLP, isolamento entre organizações exercitado em 200 rotas | a base de dados só reforça o isolamento em 1 tabela de 120 |
| Gravação | no servidor, por participante, capítulos, clips, legendas, transcrição, partilha com palavra-passe | a composição corre ao lado do media e rouba-lhe CPU |
| IA local | actas, tradução, legendas, sem enviar dados para fora | lenta sem GPU; ao vivo ainda é simples |
| Telefone | troncos SIP, ramais, marcação para a sala, registo e custo de chamadas | sem filas, atendedor nem correio de voz; falta prova com uma operadora real |
| Estúdio | cenas, mesa de som, sobreposições, editor, emissão para vários destinos | o destino é sempre externo |
| Webinar | só quem está em palco publica, imposto no servidor | cada espectador ainda conta como participante da sala |
| Colaboração | quadros, diagramas, chat de sala, pesquisa, calendário interno | sem canais de equipa |
| Integração | API pública, webhooks assinados, OAuth 2.1, MCP para agentes, Odoo | API pública com 12 operações; sem SDK |
| Avisos | Web Push com a aplicação fechada | por ver num telemóvel real |

## 2. O que falta para o nível do Teams

| Prioridade | Falta | Estado no código |
|---|---|---|
| 1 | Sala de 40 sem vídeos em falta (`B-12`) | reproduzido em Outubro; causa por provar; sem correcção |
| 1 | Audiência de centenas ou milhares | não existe; ver secções 3 e 4 |
| 1 | Calendário Outlook e Google nos dois sentidos (`A-05`) | não existe |
| 2 | SAML 2.0 (`A-11`) | não existe; OIDC sim |
| 2 | MFA obrigatória por organização (`A-07`) | a opção grava-se, mas não obriga ninguém |
| 2 | Retenção legal e pesquisa para auditoria (`A-08`) | primeira parte em revisão no PR 389 |
| 2 | Canais e conversas de equipa (`A-06`) | não existe |
| 2 | Aplicação móvel de reuniões (`B-01`) | há um telefone SIP em Flutter; não entra em reuniões |
| 3 | Filas, atendedor automático, correio de voz (`C-01`) | não existe |
| 3 | Assistente de IA durante a reunião (`B-02`) | não existe |
| 3 | Acessibilidade verificada automaticamente (`B-09`) | não existe |
| 3 | SDK e API pública mais larga (`B-07`) | 12 operações públicas em 441 |

Certificações (SOC 2, ISO 27001) são um processo da empresa, não código.

### Os diferenciais a defender

- **Soberania:** instalação própria, IA local, sem dependência de nuvem estrangeira.
- **Telefone, reunião e estúdio num só produto.**
- **Emissão com link próprio e YouTube ao mesmo tempo.** Na [comparação da Microsoft](https://learn.microsoft.com/en-us/microsoftteams/meetings-events-feature-comparison), o Teams emite por RTMP a partir de reuniões e webinars, mas não de *town halls*.
- **Agentes por MCP**, com as permissões da pessoa.

### Os números do Teams

Segundo a [comparação](https://learn.microsoft.com/en-us/microsoftteams/meetings-events-feature-comparison) e a [visão geral](https://learn.microsoft.com/en-us/microsoftteams/overview-meetings-events) da Microsoft: até cerca de 1 000 pessoas a interagir numa reunião, mais 10 000 só a ver, e até 100 000 em grandes eventos, conforme a licença. Lidos num resumo de pesquisa a 2026-12-27; confirmar antes de usar numa proposta.

## 3. Milhares de chamadas em simultâneo

### Onde estamos

| Limite | Valor | De onde vem |
|---|---|---|
| Relay TURN em produção | cerca de 150 pessoas | 301 portas, quota 300, uma réplica |
| Servidores de media em produção | 300 pessoas | 6 réplicas × 50 (`values-production.yaml`) |
| Portas por servidor | 201 | `SFU_UDP_MIN/MAX` |
| Uma sala | 40 | medido a 2026-10-21, com o `B-12` por corrigir |
| 40 salas de 4 | 4,8 cores | medido em Outubro, sem relay nem simulcast |

### O que 1 000 chamadas pedem

Mil chamadas de 4 pessoas são 4 000 participantes. **É uma extrapolação, não uma medição:** pela última linha da tabela (0,03 cores por pessoa) dá cerca de 120 cores só para media. A 1,2 Mbps por vídeo e três vídeos recebidos por pessoa, dá cerca de 14 Gbps de saída, e o dobro ou mais se tudo passar pelo relay.

O desenho actual já reparte salas por servidores, o que serve para muitas salas pequenas. Falta:

1. **Corrigir o `B-12`.**
2. **Relay em várias instâncias**, e deixar de forçar o relay a quem se consegue ligar directamente.
3. **Escolher o servidor pela carga.** Hoje a sala cai num servidor por hash, mesmo que esteja cheio.
4. **Compor gravações fora dos servidores de media.** Medido em Outubro: 20 gravações a compor inutilizaram as chamadas.
5. **Mais do que uma sessão por porta UDP**, ou um intervalo maior.
6. **Um teste de carga permanente**, com browsers, relay e o gerador noutra máquina. Metas: 200, 1 000 e 4 000 participantes, por esta ordem.

Só depois faz sentido decidir se uma sala deve atravessar vários servidores. Um evento grande não precisa disso: precisa de uma emissão.

## 4. Emissão ao vivo com link próprio e YouTube

### Hoje

O browser compõe e codifica. O servidor recebe um só sinal e lança **um processo por destino**, que copia o vídeo sem o recodificar. Se um destino cai, os outros continuam. São até 4 destinos por emissão e 2 emissões por servidor.

**O link próprio está feito** (Seiva e dxjs). No Estúdio, «Criar link próprio» dá um endereço `…/#/live/<código>`, que serve para todas as emissões seguintes. Pode ser para quem tiver o link, sem conta, ou só para membros da organização. Provado de ponta a ponta com `web/e2e/directo-link-proprio.mjs`: um espectador sem conta viu a emissão a 1080p enquanto um receptor RTMP recebia, e continuou a ver quando o RTMP caiu.

O link é mais um destino, que escreve HLS em vez de RTMP. Custo medido, com os mesmos parâmetros do servidor, 1080p a 30 imagens, 24 segundos, uma fonte para os dois destinos:

| Destino | Resultado | CPU gasta em 24 s |
|---|---|---|
| Link próprio (HLS) | H.264 1920×1080 + AAC, reproduzível | 0,32 s (1,4 % de um core) |
| RTMP (receptor local no lugar do YouTube) | H.264 1920×1080 + AAC, recebido por inteiro | 0,39 s (1,7 %) |

**Não foi ensaiado** com o YouTube real, num telemóvel nem com muitos espectadores.

### O que falta

1. **Cache à frente dos segmentos.** O servidor já manda os cabeçalhos certos, mas nenhuma cache está configurada. É ela que permite milhares de espectadores.
2. Rever a emissão no mesmo link depois de acabar.
3. Uma segunda qualidade, mais baixa, e a contagem de espectadores.
4. Emitir para o link a partir da sala. Hoje é só a partir do Estúdio.

A 4,5 Mbps, **mil espectadores são 4,5 Gbps**. Sem cache ou CDN, a rede é o limite, não o servidor. Uma segunda qualidade mais baixa ajuda muito em redes móveis, mas obriga a recodificar.

Uma sala com cifra ponta a ponta continua a não poder emitir. É uma recusa de propósito.

## 5. Ordem recomendada

| Passo | O que se entrega | Como se sabe que está feito |
|---|---|---|
| 1 | `B-12` corrigido | sala de 40 com simulcast, 98 % dos vídeos, três vezes seguidas |
| 2 ✅ | Link próprio de emissão, feito já em Seiva e dxjs | link e YouTube ao mesmo tempo, com um a cair sem levar o outro |
| 3 | Relay múltiplo, colocação por carga, composição à parte | 1 000 participantes medidos |
| 4 | Calendário, SAML, MFA obrigatória, retenção legal | cada um com um teste de ponta a ponta |
| 5 | Canais de equipa e aplicação móvel | — |

A migração para Seiva e dxjs corre ao lado: ver o [plano](plano-reescrita-seiva-dxjs.md).
