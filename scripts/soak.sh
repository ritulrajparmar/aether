#!/usr/bin/env bash
# Gate 1 soak (HANDOFF.md §6 Phase 1): run aetherd under steady mixed traffic and check that its
# open-FD count stays constant and its memory stays bounded (macOS: phys_footprint, which also
# counts compressed pages that RSS misses, F-15; elsewhere RSS), that the engine is never restarted,
# that nothing answers with an unexpected status, and that SIGTERM leaves no process behind.
#
#   scripts/soak.sh                        # 24 h against the fixture engine
#   scripts/soak.sh --duration 3m --interval 5s          # quick check (CI)
#   scripts/soak.sh --engine .engines/llama-b12774/llama-server \
#                   --model /path/to/model.gguf          # real engine (or --model org/repo:Q8_0)
#
# Options:
#   --duration D   total traffic time (s, m or h suffix; default 24h)
#   --interval D   sampling interval (default 60s)
#   --engine PATH  llama-server binary (default: the aetherd-fake-engine test fixture)
#   --model SPEC   real engine only: absolute .gguf path or Hugging Face repo[:quant]
#   --workers N    parallel workers per chat traffic kind (default 2)
#   --release      build and run the release profile
#   --out DIR      where to keep samples.csv, aetherd.log and the data dir (default: mktemp)
# Thresholds (environment): SOAK_FD_SLACK (8 FDs), SOAK_MEM_GROWTH_PCT (10),
#   SOAK_MEM_SLACK_KIB (16384). Exit status 0 = pass, 1 = fail, 2 = usage or setup error.
set -euo pipefail

secs() { # 90 | 90s | 30m | 24h → seconds
  local v=$1
  case $v in
    *h) echo $((${v%h} * 3600)) ;; *m) echo $((${v%m} * 60)) ;; *s) echo "${v%s}" ;;
    *[!0-9]*|'') echo "bad duration: $v" >&2; exit 2 ;; *) echo "$v" ;;
  esac
}

DURATION=86400 INTERVAL=60 ENGINE="" MODEL="" WORKERS=2 PROFILE=debug OUT=""
while [ $# -gt 0 ]; do
  case $1 in
    --duration) DURATION=$(secs "$2"); shift 2 ;;
    --interval) INTERVAL=$(secs "$2"); shift 2 ;;
    --engine) ENGINE=$2; shift 2 ;;
    --model) MODEL=$2; shift 2 ;;
    --workers) WORKERS=$2; shift 2 ;;
    --release) PROFILE=release; shift ;;
    --out) OUT=$2; shift 2 ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
FD_SLACK=${SOAK_FD_SLACK:-8}
MEM_PCT=${SOAK_MEM_GROWTH_PCT:-10}
MEM_SLACK=${SOAK_MEM_SLACK_KIB:-16384}
if [ -n "$ENGINE" ] && [ -z "$MODEL" ]; then echo "--engine needs --model" >&2; exit 2; fi
if [ "$INTERVAL" -lt 1 ] || [ $((DURATION / INTERVAL)) -lt 8 ]; then
  echo "--duration must be at least 8 intervals" >&2; exit 2
fi

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
if [ "$PROFILE" = release ]; then cargo build -q --release --bins; else cargo build -q --bins; fi
BIN=$ROOT/target/$PROFILE
OUT=${OUT:-$(mktemp -d "${TMPDIR:-/tmp}/aether-soak.XXXXXX")}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
H=$OUT/home
rm -rf "$H" "$OUT"/codes.* "$OUT/samples.csv" "$OUT/pause"
mkdir -p "$H"
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
U=http://127.0.0.1:$PORT

if [ -z "$ENGINE" ]; then
  MODEL_ID=fake
  printf 'gateway_port = %s\n[engine]\nbinary = "%s"\n' "$PORT" "$BIN/aetherd-fake-engine" > "$H/config.toml"
else
  MODEL_ID=soak
  case $MODEL in
    /*) SRC="path = \"$MODEL\"" ;;
    *) SRC="hf_repo = \"$MODEL\"" ;;
  esac
  printf 'gateway_port = %s\n[engine]\nbinary = "%s"\n[[models]]\nname = "soak"\n%s\nctx_size = 4096\n' \
    "$PORT" "$(cd "$(dirname "$ENGINE")" && pwd)/$(basename "$ENGINE")" "$SRC" > "$H/config.toml"
fi

fds() {
  if [ -d "/proc/$1/fd" ]; then ls "/proc/$1/fd" 2>/dev/null | wc -l | tr -d ' '
  else lsof -n -P -p "$1" 2>/dev/null | tail -n +2 | wc -l | tr -d ' '; fi
}
rss() { ps -o rss= -p "$1" 2>/dev/null | tr -d ' '; }
mem() { # KiB: phys_footprint on macOS (F-37: `phys_footprint: 547 MB`), else RSS
  local f
  f=$(footprint -p "$1" 2>/dev/null | awk '$1 == "phys_footprint:" {
        m = ($3 == "B") ? 1/1024 : ($3 == "KB") ? 1 : ($3 == "MB") ? 1024 : ($3 == "GB") ? 1048576 : -1
        if (m > 0) printf "%d", $2 * m }') || true
  if [ -n "$f" ]; then echo "$f"; else rss "$1"; fi
}
group_procs() { ps -A -o pgid= | awk -v g="$1" '$1 == g' | wc -l | tr -d ' '; }

PIDS=()
DAEMON=""
cleanup() {
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null || true; done
  if [ -n "$DAEMON" ] && kill -0 "$DAEMON" 2>/dev/null; then kill -TERM "$DAEMON" 2>/dev/null || true; fi
}
trap cleanup EXIT INT TERM

AETHER_HOME="$H" "$BIN/aetherd" run > "$OUT/aetherd.log" 2>&1 &
DAEMON=$!
for _ in $(seq 120); do curl -s -o /dev/null "$U/health" && break; sleep 0.5; done
T=$(cat "$H/token")
ADMIN=(-H "Authorization: Bearer $T")
ready=""
for _ in $(seq 600); do # a real engine may download or load first
  if curl -s "${ADMIN[@]}" "$U/v1/aether/status" | grep -q '"ready"'; then ready=1; break; fi
  kill -0 "$DAEMON" 2>/dev/null || break
  sleep 0.5
done
[ -n "$ready" ] || { echo "engine never became ready; see $OUT/aetherd.log" >&2; exit 2; }
EPID=$(cat "$H/run/engine.pid")

mkclient() { # name priority → token
  curl -s "${ADMIN[@]}" -H 'content-type: application/json' \
    -d "{\"name\":\"$1\",\"priority\":\"$2\"}" "$U/v1/aether/clients" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])'
}
TI=$(mkclient soak-interactive interactive)
TA=$(mkclient soak-agent agent)
TB=$(mkclient soak-batch batch)

END=$((SECONDS + DURATION))
code() { curl -s -o /dev/null -w '%{http_code}\n' "$@" || true; }
chat_body() { # stream?
  printf '{"model":"%s","stream":%s,"max_tokens":16,"messages":[{"role":"system","content":"You are terse."},{"role":"user","content":"Say ok %s"}]}' \
    "$MODEL_ID" "$1" "$RANDOM"
}
worker() { # name: loops until END, appending HTTP codes to codes.<name>
  local name=$1 f=$OUT/codes.$1 n=0
  while [ $SECONDS -lt $END ]; do
    n=$((n + 1))
    case $name in interactive*|agent*|abort*)
      # Hold chat traffic while admin unloads the model: an unload with a request in flight
      # fails that request with a 500 after the router's 10 s kill timeout (F-40).
      if [ -e "$OUT/pause" ]; then sleep 0.2; continue; fi ;;
    esac
    case $name in
      interactive*) code -H "Authorization: Bearer $TI" -H 'content-type: application/json' \
          -d "$(chat_body false)" "$U/v1/chat/completions" >> "$f" ;;
      agent*) code -N -H "Authorization: Bearer $TA" -H 'content-type: application/json' \
          -d "$(chat_body true)" "$U/v1/chat/completions" >> "$f" ;;
      abort*) # a stream the client walks away from mid-way (recorded as incomplete_stream)
        curl -s -N -o /dev/null --max-time 0.12 -H "Authorization: Bearer $TB" \
          -H 'content-type: application/json' -d "$(chat_body true)" "$U/v1/chat/completions" || true ;;
      admin)
        for p in status "requests?limit=50" "logs?limit=200" clients; do
          code "${ADMIN[@]}" "$U/v1/aether/$p" >> "$f"
        done
        if [ -n "$ENGINE" ]; then
          code "${ADMIN[@]}" "$U/v1/aether/models" >> "$f"
          curl -s -N -o /dev/null --max-time 1 "${ADMIN[@]}" "$U/v1/aether/models/sse" || true
          if [ $((n % 100)) -eq 0 ]; then # model churn: the next chat reloads it
            touch "$OUT/pause"; sleep 3
            code -X POST "${ADMIN[@]}" "$U/v1/aether/models/$MODEL_ID/unload" >> "$f"
            rm -f "$OUT/pause"
          fi
        fi
        sleep 0.5 ;;
      churn) # client tokens created and revoked
        code "${ADMIN[@]}" -H 'content-type: application/json' \
          -d '{"name":"soak-churn","priority":"batch"}' "$U/v1/aether/clients" >> "$f"
        code -X DELETE "${ADMIN[@]}" "$U/v1/aether/clients/soak-churn" >> "$f"
        sleep 0.5 ;;
      reject) # unauthenticated and forged-Host requests
        code "$U/v1/models" | sed 's/^401$/rejected/' >> "$f"
        code -H "Authorization: Bearer $T" -H 'Host: evil.example' "$U/v1/models" |
          sed 's/^403$/rejected/' >> "$f"
        sleep 0.5 ;;
    esac
  done
}
for i in $(seq "$WORKERS"); do
  worker "interactive$i" & PIDS+=($!)
  worker "agent$i" & PIDS+=($!)
  worker "abort$i" & PIDS+=($!)
done
for w in admin churn reject; do worker "$w" & PIDS+=($!); done

echo "soak: ${DURATION}s, sample every ${INTERVAL}s, daemon $DAEMON, engine $EPID, out $OUT"
echo "t,fds,mem_kib,rss_kib,engine_procs,engine_pid,db_bytes" > "$OUT/samples.csv"
dead=""
while [ $SECONDS -lt $END ]; do
  sleep "$INTERVAL"
  kill -0 "$DAEMON" 2>/dev/null || { dead=1; break; }
  pid_now=$(cat "$H/run/engine.pid" 2>/dev/null || echo 0)
  db=$(wc -c < "$H/aether.db" 2>/dev/null | tr -d ' ' || echo 0)
  row="$SECONDS,$(fds "$DAEMON"),$(mem "$DAEMON"),$(rss "$DAEMON"),$(group_procs "$EPID"),$pid_now,$db"
  echo "$row" >> "$OUT/samples.csv"
  echo "  $row"
done
for p in "${PIDS[@]}"; do wait "$p" 2>/dev/null || true; done
PIDS=()

# Shutdown: SIGTERM must end the daemon with status 0 and leave no engine process.
rc=dead
if [ -z "$dead" ]; then
  kill -TERM "$DAEMON"
  for _ in $(seq 60); do kill -0 "$DAEMON" 2>/dev/null || break; sleep 0.5; done
  if kill -0 "$DAEMON" 2>/dev/null; then rc=hung; kill -KILL "$DAEMON"; fi
  wait "$DAEMON" && rc=0 || { [ "$rc" = hung ] || rc=$?; }
fi
DAEMON=""
sleep 1
left=$(group_procs "$EPID")

python3 - "$OUT" "$EPID" "$rc" "$left" "$FD_SLACK" "$MEM_PCT" "$MEM_SLACK" <<'PY'
import collections, csv, glob, os, sys
out, epid, rc, left = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
fd_slack, mem_pct, mem_slack = int(sys.argv[5]), float(sys.argv[6]), int(sys.argv[7])
rows = list(csv.DictReader(open(f"{out}/samples.csv")))
fail = []
def check(ok, msg):
    print(("PASS " if ok else "FAIL ") + msg)
    if not ok:
        fail.append(msg)

check(rc == "0", f"daemon exited with status 0 on SIGTERM (got {rc})")
check(left == 0, f"no engine process left after shutdown ({left} left)")
# Ignore the first 10% as warm-up, then compare the late half with the early half.
steady = rows[max(1, len(rows) // 10):]
check(len(steady) >= 4, f"enough samples after warm-up ({len(steady)})")
if len(steady) >= 4:
    early, late = steady[: len(steady) // 2], steady[len(steady) // 2 :]
    mx = lambda rs, k: max(int(r[k]) for r in rs)
    fe, fl = mx(early, "fds"), mx(late, "fds")
    check(fl <= fe + fd_slack, f"FD count constant: early max {fe}, late max {fl} (slack {fd_slack})")
    me, ml = mx(early, "mem_kib"), mx(late, "mem_kib")
    lim = int(me * (1 + mem_pct / 100)) + mem_slack
    check(ml <= lim, f"memory bounded: early max {me} KiB, late max {ml} KiB (limit {lim})")
pids = {r["engine_pid"] for r in rows}
check(pids == {epid}, f"engine never restarted (pids seen: {sorted(pids)})")
# Status codes per traffic kind.
want = {"interactive": {"200"}, "agent": {"200"}, "admin": {"200"},
        "churn": {"200", "201", "204"}, "reject": {"rejected"}}
total = 0
for f in sorted(glob.glob(f"{out}/codes.*")):
    kind = os.path.basename(f)[6:].rstrip("0123456789")
    c = collections.Counter(l.strip() for l in open(f) if l.strip())
    total += sum(c.values())
    bad = {k: v for k, v in c.items() if k not in want.get(kind, set())}
    check(not bad and c, f"{os.path.basename(f)}: {dict(c)}")
log = open(f"{out}/aetherd.log", errors="replace").read()
check("panicked" not in log, "no panic in aetherd.log")
print(f"{total} checked requests, {len(rows)} samples; data in {out}")
sys.exit(1 if fail else 0)
PY
