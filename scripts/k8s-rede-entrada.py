#!/usr/bin/env python3
"""A entrada na rede dos manifestos k8s: quem está fechado tem de ter porta.

PORQUE EXISTE. O `deploy/k8s/10-contas-e-rede.yaml` fecha a entrada em todos os
pods do namespace (`fecha-a-entrada`) e abre depois carga a carga. Uma carga
nova sem a sua abertura não dá erro nenhum: renderiza, aplica, fica `Ready` (as
sondas são do kubelet, que a política não corta) e ninguém lhe chega. Foi assim
que o Ollama, o Open WebUI e o coturn ficaram fechados até 2026-12-29, e que a
base só abria a um namespace que não existe.

Em cada render recebido, avaliando as NetworkPolicy como o CNI as avalia:
  1. todo o Deployment/StatefulSet tem alguma política que lhe abre a entrada, e
     cada porta de um Service que o selecciona está aberta para alguém;
  2. os caminhos que o produto usa passam (CAMINHOS), e os que não deve ter
     estão fechados (FECHADOS) — é o que apanha uma origem mal escrita;
  3. a gama de relay do coturn está aberta por inteiro.

O laboratório (`make cluster`) não passa por render: aplica ficheiros à mão, com
a voz por cima. Mede-se o conjunto que ele aplica, com os caminhos da voz. E em
cada sítio que aplica à mão o servidor e a web (`make stage`, `make prod`,
`make cluster` e os dois papéis do Ansible) as ServiceAccounts têm de vir antes: sem elas nenhum pod nasce.

O whisper e os dados sem Helm são opt-in e não saem em render nenhum: juntam-se
aqui a cada um, porque se aplicam por cima deste mesmo namespace.

Uso:  k8s-rede-entrada.py RENDER.yaml...
"""

import os
import re
import sys

import yaml

NS = "ngolacloud-meet"
OPT_IN = ["deploy/k8s/09-whisper.yaml", "deploy/k8s/52-data-plain.yaml"]
CLUSTER = [f"deploy/k8s/{f}" for f in (
    "10-contas-e-rede.yaml", "02-server.yaml", "03-web.yaml",
    "cluster/coturn.yaml", "cluster/voice.yaml")]
META_NS = "kubernetes.io/metadata.name"


def pod(ns=NS, **etiquetas):
    return ns, etiquetas


SERVIDOR = pod(app="delonix-server")
MIGRA = pod(app="delonix-server-migrate")
WEBUI = pod(app="delonix-open-webui")
INGRESS = pod("ingress-nginx", app="ingress-nginx")
ESTRANHO = pod("outro-namespace", app="delonix-server")
# Pods que não estão em ficheiro nenhum do repo: os dos charts Bitnami e o que o
# cert-manager cria. As etiquetas são as que esses projectos lhes põem.
PG_HELM = (NS, {"app.kubernetes.io/instance": "delonix-postgres"})
REDIS_HELM = (NS, {"app.kubernetes.io/instance": "delonix-redis"})
SOLVER = (NS, {"acme.cert-manager.io/http01-solver": "true"})
OLLAMA, COTURN = pod(app="delonix-ollama"), pod(app="coturn")
WHISPER = pod(app="delonix-whisper")
PG, REDIS = pod(app="delonix-postgres"), pod(app="delonix-redis")

CAMINHOS = [
    ("servidor → Ollama", SERVIDOR, OLLAMA, "TCP", 11434),
    ("Open WebUI → Ollama", WEBUI, OLLAMA, "TCP", 11434),
    ("ingress → Open WebUI", INGRESS, WEBUI, "TCP", 8080),
    ("ingress → whisper", INGRESS, WHISPER, "TCP", 8000),
    ("ingress → solver HTTP-01", INGRESS, SOLVER, "TCP", 8089),
    ("Internet → coturn", None, COTURN, "UDP", 3478),
    ("servidor → Postgres", SERVIDOR, PG, "TCP", 5432),
    ("migração → Postgres", MIGRA, PG, "TCP", 5432),
    ("servidor → Redis", SERVIDOR, REDIS, "TCP", 6379),
    ("servidor → Postgres (Helm)", SERVIDOR, PG_HELM, "TCP", 5432),
    ("migração → Postgres (Helm)", MIGRA, PG_HELM, "TCP", 5432),
    ("réplica → primário do Postgres (Helm)", PG_HELM, PG_HELM, "TCP", 5432),
    ("servidor → Redis (Helm)", SERVIDOR, REDIS_HELM, "TCP", 6379),
    ("Redis → Redis (Helm)", REDIS_HELM, REDIS_HELM, "TCP", 6379),
    ("Redis → Sentinel (Helm)", REDIS_HELM, REDIS_HELM, "TCP", 26379),
]
FECHADOS = [
    ("outro namespace → Ollama", ESTRANHO, OLLAMA, "TCP", 11434),
    ("outro namespace → Postgres", ESTRANHO, PG, "TCP", 5432),
    ("Open WebUI → Postgres", WEBUI, PG, "TCP", 5432),
    ("Open WebUI → Postgres (Helm)", WEBUI, PG_HELM, "TCP", 5432),
    ("outro namespace → Open WebUI", ESTRANHO, WEBUI, "TCP", 8080),
    ("outro namespace → whisper", ESTRANHO, WHISPER, "TCP", 8000),
]

FS, BORDO, PBX = pod(app="freeswitch"), pod(app="kamailio"), pod(app="pbx-cliente")
CAMINHOS_VOZ = [
    ("FreeSWITCH → servidor interno", FS, SERVIDOR, "TCP", 8181),
    ("bordo → servidor interno", BORDO, SERVIDOR, "TCP", 8181),
    ("servidor → ESL", SERVIDOR, FS, "TCP", 8021),
    ("bordo → FreeSWITCH", BORDO, FS, "UDP", 5080),
    ("ramal de fora → FreeSWITCH", None, FS, "UDP", 5070),
    ("áudio do PBX → FreeSWITCH", PBX, FS, "UDP", 16384),
    ("áudio do PBX → FreeSWITCH", PBX, FS, "UDP", 32768),
    ("áudio do FreeSWITCH → PBX", FS, PBX, "UDP", 10000),
    ("PBX → bordo", PBX, BORDO, "UDP", 5060),
    ("central → bordo, por TLS", PBX, BORDO, "TCP", 5061),
    ("FreeSWITCH → bordo", FS, BORDO, "UDP", 5060),
    ("bordo → PBX", BORDO, PBX, "UDP", 5060),
]
FECHADOS_VOZ = [
    ("PBX → ESL", PBX, FS, "TCP", 8021),
    ("PBX → FreeSWITCH sem passar pelo bordo", PBX, FS, "UDP", 5080),
    ("PBX → servidor interno", PBX, SERVIDOR, "TCP", 8181),
]


def casa(sel, etiquetas):
    """Um LabelSelector contra as etiquetas. `{}` casa com tudo."""
    if not (sel.get("matchLabels") or {}).items() <= etiquetas.items():
        return False
    for e in sel.get("matchExpressions") or []:
        tem, v = e["key"] in etiquetas, etiquetas.get(e["key"])
        ok = {
            "In": tem and v in e.get("values", []),
            "NotIn": not tem or v not in e.get("values", []),
            "Exists": tem,
            "DoesNotExist": not tem,
        }[e["operator"]]
        if not ok:
            return False
    return True


def origem_casa(regra, origem, ns_politica):
    if not regra.get("from"):
        return True  # sem `from`: qualquer origem
    if origem is None:  # um endereço fora do cluster: só um ipBlock o deixa entrar
        return any("0.0.0.0/0" == (o.get("ipBlock") or {}).get("cidr") for o in regra["from"])
    ns, etiquetas = origem
    for o in regra["from"]:
        if "ipBlock" in o:
            continue
        ns_ok = (casa(o["namespaceSelector"], {META_NS: ns}) if "namespaceSelector" in o
                 else ns == ns_politica)
        if ns_ok and casa(o.get("podSelector") or {}, etiquetas):
            return True
    return False


def porta_casa(regra, proto, porta, nomes):
    if not regra.get("ports"):
        return True
    for p in regra["ports"]:
        if p.get("protocol", "TCP") != proto:
            continue
        ini = p.get("port")
        if ini is None:
            return True
        if isinstance(ini, str):
            ini = nomes.get(ini)
        if ini is not None and ini <= porta <= p.get("endPort", ini):
            return True
    return False


def regras(docs, destino):
    """(fechado?, regras de entrada) de um pod, somando as políticas que o apanham."""
    ns, etiquetas = destino
    apanham = [d for d in docs if d["kind"] == "NetworkPolicy" and d["metadata"].get("namespace") == ns
               and "Ingress" in d["spec"].get("policyTypes", ["Ingress"])
               and casa(d["spec"].get("podSelector") or {}, etiquetas)]
    return bool(apanham), [r for d in apanham for r in d["spec"].get("ingress") or []]


def entra(docs, origem, destino, proto, porta):
    fechado, rs = regras(docs, destino)
    return not fechado or any(
        origem_casa(r, origem, destino[0]) and porta_casa(r, proto, porta, {}) for r in rs)


def verifica(nome, docs, caminhos=CAMINHOS, fechados=FECHADOS):
    erros = []
    for d in (x for x in docs if x["kind"] in ("Deployment", "StatefulSet")):
        tpl = d["spec"]["template"]
        # A NetworkPolicy não se aplica a pods na rede do nó.
        if tpl["spec"].get("hostNetwork"):
            continue
        ns, quem = d["metadata"].get("namespace"), f"{d['kind']} {d['metadata']['name']}"
        etiquetas = tpl["metadata"]["labels"]
        fechado, rs = regras(docs, (ns, etiquetas))
        if not fechado:
            continue
        if not rs:
            erros.append(f"[{nome}] o {quem} está fechado e nenhuma NetworkPolicy lhe abre a entrada — "
                         "fica `Ready` e ninguém lhe chega")
            continue
        nomes = {p["name"]: p["containerPort"] for c in tpl["spec"]["containers"]
                 for p in c.get("ports", []) if "name" in p}
        for s in (x for x in docs if x["kind"] == "Service" and x["metadata"].get("namespace") == ns):
            sel = s["spec"].get("selector")
            if not sel or not sel.items() <= etiquetas.items():
                continue
            for p in s["spec"]["ports"]:
                alvo = p.get("targetPort", p["port"])
                alvo = nomes.get(alvo, alvo)
                proto = p.get("protocol", "TCP")
                if not isinstance(alvo, int) or not any(porta_casa(r, proto, alvo, nomes) for r in rs):
                    erros.append(f"[{nome}] o Service {s['metadata']['name']} manda para {quem} "
                                 f"{alvo}/{proto} e nenhuma NetworkPolicy abre essa porta")

    for quem, o, d, proto, porta in caminhos:
        if not entra(docs, o, d, proto, porta):
            erros.append(f"[{nome}] {quem} ({porta}/{proto}): a NetworkPolicy não deixa passar")
    for quem, o, d, proto, porta in fechados:
        if entra(docs, o, d, proto, porta):
            erros.append(f"[{nome}] {quem} ({porta}/{proto}): passa, e não devia")

    for d in (x for x in docs if x["kind"] == "Deployment" and x["metadata"]["name"] == "coturn"):
        args = " ".join(a for c in d["spec"]["template"]["spec"]["containers"] for a in c.get("args") or [])
        gama = [re.search(rf"--{k}-port=(\d+)", args) for k in ("min", "max")]
        if not all(gama):
            erros.append(f"[{nome}] coturn: não encontrei --min-port/--max-port")
            continue
        ini, fim = (int(m.group(1)) for m in gama)
        fechadas = [p for p in range(ini, fim + 1) if not entra(docs, None, COTURN, "UDP", p)]
        if fechadas:
            erros.append(f"[{nome}] coturn: {len(fechadas)} portas da gama de relay {ini}-{fim} estão "
                         f"fechadas (a primeira é a {fechadas[0]}) — alinha a NetworkPolicy com o turnserver")
    return erros


PAPEL = "deploy/ansible/roles/{}/tasks/main.yml"
GAMA_ANSIBLE = "port: 49152, endPort: 59152"


def applies(tarefas):
    """O texto das tarefas de Ansible que correm `kubectl apply`, por ordem."""
    for t in tarefas:
        if "block" in t:
            yield from applies(t["block"])
            continue
        texto = str({k: v for k, v in t.items() if k != "name"})
        if re.search(r"kubectl.*apply -f", texto, re.S):
            yield texto


def contas_antes():
    """As ServiceAccounts aplicam-se antes de quem as refere (ou no mesmo apply)."""
    with open("Makefile", encoding="utf-8") as f:
        make = f.read()
    with open("scripts/cluster.sh", encoding="utf-8") as f:
        sitios = {"scripts/cluster.sh": f.read()}
    for alvo in ("stage", "prod"):
        m = re.search(rf"^{alvo}:.*\n((?:\t.*\n)+)", make, re.M)
        sitios[f"make {alvo}"] = m.group(1) if m else ""
    erros = []
    for papel in ("k8s_app", "kind_host"):
        with open(PAPEL.format(papel), encoding="utf-8") as f:
            bruto = f.read()
        sitios[f"Ansible {papel}"] = "\n".join(applies(yaml.safe_load(bruto)))
        # O k8s_app troca a gama do coturn por texto: se o manifesto mudar de
        # forma, a troca deixa de casar e não dá erro nenhum.
        if papel == "k8s_app":
            with open("deploy/k8s/10-contas-e-rede.yaml", encoding="utf-8") as f:
                if GAMA_ANSIBLE not in bruto or f.read().count(GAMA_ANSIBLE) != 1:
                    erros.append(f"Ansible {papel}: a troca da gama do coturn já não casa com o "
                                 "10-contas-e-rede.yaml — um `turn.min_port` próprio ficava fechado")
    for sitio, texto in sitios.items():
        # Sem os comentários: citar o ficheiro não é aplicá-lo.
        texto = "\n".join(li for li in texto.splitlines() if not re.match(r"[\s@]*#", li))
        contas = texto.find("10-contas-e-rede.yaml")
        for f in ("02-server.yaml", "03-web.yaml"):
            onde = texto.find(f)
            if onde < 0:
                erros.append(f"{sitio}: já não encontro o apply do {f} — este portão deixou de o saber ler")
            elif not 0 <= contas < onde:
                erros.append(f"{sitio}: aplica o {f} sem o 10-contas-e-rede.yaml antes — a ServiceAccount "
                             "não existe e nenhum pod nasce (FailedCreate)")
    return erros


def ler(caminho):
    with open(caminho, encoding="utf-8") as f:
        return [d for d in yaml.safe_load_all(f) if d]


def main():
    if len(sys.argv) < 2:
        print("✗ rede: falta o render a verificar")
        return 1
    extra = [d for c in OPT_IN for d in ler(c)]
    erros = []
    for caminho in sys.argv[1:]:
        erros += verifica(os.path.basename(caminho).removesuffix(".yaml"), ler(caminho) + extra)
    erros += verifica("make cluster", [d for c in CLUSTER for d in ler(c)] + extra,
                      CAMINHOS + CAMINHOS_VOZ, FECHADOS + FECHADOS_VOZ)
    erros += contas_antes()
    for e in erros:
        print("✗ " + e)
    if erros:
        return 1
    print(f"  ✓ rede: em {len(sys.argv) - 1} renders e no make cluster, toda a carga fechada tem a sua abertura, "
          f"{len(CAMINHOS)} caminhos passam e {len(FECHADOS)} ficam fechados "
          f"(mais {len(CAMINHOS_VOZ)} e {len(FECHADOS_VOZ)} da voz); as contas vêm antes de quem as usa")
    return 0


if __name__ == "__main__":
    sys.exit(main())
