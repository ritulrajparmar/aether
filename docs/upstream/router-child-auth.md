# Draft: router children should require the router's API key

**Status:** draft, not filed. **Fact:** F-22 in `docs/FACTS.md`. **Build:** b12774 (v1.1.0).

## Problem

In router mode, `llama-server` spawns one child `llama-server` per loaded model on
`127.0.0.1:<random port>` and proxies requests to it. The router's `--api-key` /
`--api-key-file` is not passed to the children, and a `[*]` or per-model preset entry
`api-key-file = …` is dropped too. A child therefore serves every endpoint without
authentication.

Any local process, including one run by another local user, can find the port (`lsof`, or a
loopback port scan) and use the loaded model directly. That bypasses the router's key and any
gateway in front of it. The router itself logs "router mode enabled - do not expose to untrusted
environments", but children are reachable even when the router is protected.

With default CORS (`*`, Origin reflected; F-07), a web page in the user's browser can also call a
child once it guesses the port. Setting `--cors-origins` on the router stops that, because
children inherit it.

## Evidence (b12774, macOS arm64)

```text
router: llama-server --host 127.0.0.1 --port 47997 --api-key-file key --models-preset p.ini
p.ini:  [*] api-key-file = key   /   [m] hf-repo = ggml-org/Qwen3-0.6B-GGUF:Q8_0
GET /models → m.status.args = [... "--host","127.0.0.1","--port","62541","--alias","m", ...]   (no key)
curl http://127.0.0.1:62541/v1/chat/completions   (no Authorization)   → 200
```

## Proposed change

The router generates a random per-child secret at spawn, passes it to the child the way
`--api-key-file` does (a 0600 file or an inherited fd, never argv), and adds it to every
proxied request. Clients keep using the router's own keys; children accept only the
router's secret. Optionally, bind children to a Unix socket in a 0700 directory when the platform
supports it (F-16 shows `--host <path>` already works for a server).

## Aether's temporary position

Aether can't fix this from outside: the router drops the key flag. Until upstream lands:

- aetherd sets `--cors-origins http://127.0.0.1:<gateway_port>`, which children inherit, so
  browsers on foreign origins get 403 (`Config::resolved_engine`).
- The remaining exposure, local processes only, is documented in the README threat model
  (TODO, Phase 1) and FACTS F-22.
- No adapter: re-implementing child spawning would violate "never reimplement router mode".
