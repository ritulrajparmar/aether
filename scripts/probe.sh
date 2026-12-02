#!/usr/bin/env bash
# Phase 0 fact probe. Run on the TARGET machine (your Mac). Captures raw evidence for every
# UNVERIFIED item in docs/FACTS.md into docs/facts/raw-<timestamp>/. It changes nothing on the
# system except starting and stopping a temporary llama-server on a random loopback port.
#
# Usage:
#   scripts/probe.sh [path/to/llama-server] [hf-repo:quant-for-a-small-test-model]
# Example:
#   scripts/probe.sh "$(command -v llama-server)" ggml-org/Qwen3-0.6B-GGUF:Q8_0
#
# The model argument is optional; without it, only static/router facts are captured.
set -euo pipefail

BIN="${1:-$(command -v llama-server || true)}"
MODEL="${2:-}"
[[ -x "$BIN" ]] || { echo "llama-server not found; pass its path as \$1" >&2; exit 1; }

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/docs/facts/raw-$(date +%Y%m%dT%H%M%S)"
mkdir -p "$OUT"
echo "writing evidence to $OUT"

{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -a)"
  [[ "$(uname)" == "Darwin" ]] && sw_vers || true
  echo "binary: $BIN"
  "$BIN" --version 2>&1 || true
} > "$OUT/env.txt"

"$BIN" --help > "$OUT/help.txt" 2>&1 || true

# F-01..F-08: flag presence and defaults, straight from --help.
{
  for f in '--port' '--host' '-fa' '--flash-attn' '--cache-type-k' '--cache-type-v' '-ctv' \
           '--api-key' '--api-key-file' '--cors-origins' '--metrics' '--models-dir' \
           '--models-preset' '--models-max' '--models-memory-margin' '--sleep-idle-seconds' \
           '--load-mode' '--spec-type' '--draft' '--cache-ram' '--fit' '--jinja' '--rerank' '--pooling'; do
    if grep -qE -- "(^|[ ,])${f}([ ,=]|$)" "$OUT/help.txt"; then
      echo "PRESENT  $f :: $(grep -E -- "(^|[ ,])${f}([ ,=]|$)" "$OUT/help.txt" | head -1 | tr -s ' ')"
    else
      echo "ABSENT   $f"
    fi
  done
} > "$OUT/flags.txt"
cat "$OUT/flags.txt"

if [[ "$(uname)" == "Darwin" ]]; then
  { sysctl iogpu.wired_limit_mb 2>&1 || true; sysctl hw.memsize; memory_pressure -Q 2>&1 | tail -3 || true; } > "$OUT/macos-memory.txt"
fi

# Router-mode probe on a random loopback port with an API key.
PORT=$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
KEY="probe-$(openssl rand -hex 16)"
KEYFILE="$OUT/probe.key"; printf '%s' "$KEY" > "$KEYFILE"; chmod 600 "$KEYFILE"
KEYARG=(--api-key "$KEY")
grep -q -- '--api-key-file' "$OUT/help.txt" && KEYARG=(--api-key-file "$KEYFILE")

"$BIN" --host 127.0.0.1 --port "$PORT" "${KEYARG[@]}" --metrics > "$OUT/router.log" 2>&1 &
RPID=$!
cleanup() { kill -TERM -- "$RPID" 2>/dev/null || true; sleep 2; kill -KILL -- "$RPID" 2>/dev/null || true; }
trap cleanup EXIT

B="http://127.0.0.1:$PORT"
for _ in $(seq 1 120); do curl -fsS "$B/health" >/dev/null 2>&1 && break; sleep 0.5; done
AUTH=(-H "Authorization: Bearer $KEY")
cap() { local name="$1"; shift; { echo "\$ curl $*"; curl -sS -D - "$@" 2>&1; echo; } > "$OUT/$name.txt"; }

cap health-noauth "$B/health"                          # F-09: /health public? status when no model loaded?
cap models "${AUTH[@]}" "$B/models"                    # F-10: router model list + memory objects
cap v1-models "${AUTH[@]}" "$B/v1/models"
cap props "${AUTH[@]}" "$B/props"                      # F-11: n_ctx location
cap cors "-H" "Origin: https://evil.example" "${AUTH[@]}" "$B/v1/models"   # F-07: default CORS behaviour
cap models-sse-head "${AUTH[@]}" --max-time 3 "$B/models/sse" || true

if [[ -n "$MODEL" ]]; then
  echo "loading $MODEL (may download)…"
  cap load "${AUTH[@]}" -H 'Content-Type: application/json' -d "{\"model\":\"$MODEL\"}" "$B/models/load"
  LONG=$(python3 -c 'print("The quick brown fox. " * 400)')
  for i in 1 2; do  # second call should reuse the prompt cache -> F-13
    cap "chat-nonstream-$i" "${AUTH[@]}" -H 'Content-Type: application/json' \
      -d "{\"model\":\"$MODEL\",\"max_tokens\":16,\"messages\":[{\"role\":\"system\",\"content\":\"$LONG\"},{\"role\":\"user\",\"content\":\"Say hi\"}]}" \
      "$B/v1/chat/completions"
  done
  cap chat-stream "${AUTH[@]}" -N -H 'Content-Type: application/json' \
    -d "{\"model\":\"$MODEL\",\"stream\":true,\"stream_options\":{\"include_usage\":true},\"max_tokens\":16,\"messages\":[{\"role\":\"user\",\"content\":\"Say hi\"}]}" \
    "$B/v1/chat/completions"
  cap messages "${AUTH[@]}" -H 'Content-Type: application/json' \
    -d "{\"model\":\"$MODEL\",\"max_tokens\":16,\"messages\":[{\"role\":\"user\",\"content\":\"Say hi\"}]}" "$B/v1/messages"
  cap responses "${AUTH[@]}" -H 'Content-Type: application/json' \
    -d "{\"model\":\"$MODEL\",\"max_output_tokens\":16,\"input\":\"Say hi\"}" "$B/v1/responses"
  cap tool-call-length "${AUTH[@]}" -H 'Content-Type: application/json' \
    -d "{\"model\":\"$MODEL\",\"max_tokens\":8,\"tool_choice\":\"required\",\"tools\":[{\"type\":\"function\",\"function\":{\"name\":\"write_file\",\"parameters\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"},\"content\":{\"type\":\"string\"}},\"required\":[\"path\",\"content\"]}}}],\"messages\":[{\"role\":\"user\",\"content\":\"Write a long poem to poem.txt\"}]}" \
    "$B/v1/chat/completions"   # F-14: what a length-cut tool call looks like
  cap slots "${AUTH[@]}" "$B/slots"
  cap metrics "${AUTH[@]}" "$B/metrics"
  # F-15: memory of router children (phys_footprint vs RSS)
  if [[ "$(uname)" == "Darwin" ]]; then
    for c in $(pgrep -P "$RPID" || true); do
      { echo "child $c"; ps -o pid,rss,command -p "$c"; footprint "$c" 2>&1 | head -20 || true; } >> "$OUT/child-memory.txt"
    done
  fi
fi

echo "done. Now update docs/FACTS.md: mark each item VERIFIED or CHANGED and cite files in $OUT."
