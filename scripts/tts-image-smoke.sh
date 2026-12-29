#!/usr/bin/env bash
# ============================================================
#  Prova de fumo da imagem `delonix-tts` (tts-server/, ADR-0030), nas condições
#  do pod: uid da imagem, raiz só de leitura, sem capacidades, os limites de
#  recursos do chart e SEM REDE — o que falhar aqui falhava no cluster.
#
#   1. arranca e o /health responde 200;
#   2. diz uma frase com um token assinado, e o que sai é WAV mono a 48 kHz;
#   3. sem token, ou com outra chave, recusa (401);
#   4. a fonte do Piper vai dentro da imagem (GPL-3.0 §6) e corre como não-root.
#
#  Uso:  bash scripts/tts-image-smoke.sh IMAGEM      (DOCKER=podman para outro motor)
# ============================================================
set -euo pipefail
IMG="${1:?uso: tts-image-smoke.sh IMAGEM}"
DOCKER="${DOCKER:-docker}"

CHAVE="$(openssl rand -hex 32)"
ID="$("$DOCKER" run -d --network none --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges --cpus 2 --memory 1g -e JWT_SECRET="$CHAVE" "$IMG")"
trap '"$DOCKER" rm -f "$ID" >/dev/null' EXIT

# Corre DENTRO do contentor: com `--network none` só de lá se chega ao serviço.
"$DOCKER" exec -i "$ID" python - <<'PY' || { "$DOCKER" logs "$ID" 2>&1 | tail -30; exit 1; }
import glob, io, json, os, time, urllib.error, urllib.request, wave
import jwt

BASE = "http://127.0.0.1:8000"
t0 = time.time()
while True:
    try:
        h = json.load(urllib.request.urlopen(f"{BASE}/health", timeout=5))
        break
    except OSError:
        if time.time() - t0 > 60:
            raise SystemExit("✗ o /health não respondeu em 60 s")
        time.sleep(0.3)
print(f"  ✓ /health em {time.time() - t0:.1f} s: {h['engine']} {h['engine_version']}, {h['license']}")

def pede(chave):
    r = urllib.request.Request(f"{BASE}/synthesize", method="POST",
        data=json.dumps({"text": "Bom dia a todos, vamos começar a reunião.", "lang": "pt-PT"}).encode(),
        headers={"Content-Type": "application/json"})
    if chave:
        ficha = jwt.encode({"typ": "service", "exp": int(time.time()) + 60}, chave, algorithm="HS256")
        r.add_header("Authorization", f"Bearer {ficha}")
    return urllib.request.urlopen(r, timeout=60).read()

for vez in ("a frio", "a quente"):
    t = time.time()
    with wave.open(io.BytesIO(pede(os.environ["JWT_SECRET"]))) as w:
        assert (w.getnchannels(), w.getsampwidth(), w.getframerate()) == (1, 2, 48000), w.getparams()
        dur = w.getnframes() / w.getframerate()
        assert dur > 1 and any(w.readframes(w.getnframes())), "a voz saiu vazia"
    print(f"  ✓ {dur:.2f} s de fala em {time.time() - t:.2f} s ({vez})")

for chave, quem in ((None, "sem token"), ("x" * 64, "com outra chave")):
    try:
        pede(chave)
        raise SystemExit(f"✗ aceitou um pedido {quem}")
    except urllib.error.HTTPError as e:
        assert e.code == 401, e.code
print("  ✓ recusa pedidos sem token e com outra chave (401)")
assert glob.glob("/usr/share/piper-src/piper_tts-*.tar.gz"), "a fonte do Piper não vai na imagem"
assert os.getuid() == 65532, os.getuid()
print("  ✓ a fonte do Piper vai dentro; corre como uid 65532")
pico = int(next(l for l in open("/proc/1/status") if l.startswith("VmHWM")).split()[1]) // 1024
print(f"    memória do processo, pico: {pico} MiB")
PY
echo "✓ imagem do TTS: arranca, fala e recusa, sem rede e com a raiz só de leitura"
