import json, sys, urllib.request, urllib.error, copy
U, T, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
def call(name, path, body, extra_headers=None):
    h = {"Authorization": f"Bearer {T}", "content-type": "application/json"}
    h.update(extra_headers or {})
    req = urllib.request.Request(U + path, data=json.dumps(body).encode(), headers=h, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=180) as r:
            st, txt = r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        st, txt = e.code, e.read().decode()
    open(f"{OUT}/{name}.req.json","w").write(json.dumps(body, indent=1))
    open(f"{OUT}/{name}.resp.txt","w").write(txt)
    short = txt if len(txt) < 600 else txt[:300] + " … " + txt[-300:]
    print(f"--- {name}: {st}\n{short}\n")
    return st, txt

READ = {"name":"Read","description":"Read a file from disk.","input_schema":{"type":"object","properties":{"file_path":{"type":"string","description":"Absolute path"}},"required":["file_path"]}}
BASH = {"name":"Bash","description":"Run a shell command.","input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}
cc = {
 "model":"m","max_tokens":64000,"stream":True,
 "thinking":{"type":"adaptive","display":"omitted"},
 "output_config":{"effort":"high"},
 "context_management":{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]},
 "metadata":{"user_id":"{\"device_id\":\"x\",\"session_id\":\"y\"}"},
 "system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.211"},
           {"type":"text","text":"You are a coding agent.","cache_control":{"type":"ephemeral","ttl":"1h"}},
           {"type":"text","text":"Use the tools to answer. Be brief.","cache_control":{"type":"ephemeral","ttl":"1h"}}],
 "tools":[READ,BASH],
 "messages":[{"role":"user","content":[{"type":"text","text":"Read the file /etc/hosts using the Read tool."},
                                        {"type":"text","text":"(context)","cache_control":{"type":"ephemeral","ttl":"1h"}}]},
             {"role":"system","content":"Today's date is 2026-12-03."}]}
which = sys.argv[4] if len(sys.argv) > 4 else "all"
if which in ("all","messages"):
    call("msg-cc-full", "/v1/messages?beta=true", cc, {"anthropic-version":"2023-06-01","anthropic-beta":"claude-code-20250219,interleaved-thinking-2025-05-14"})
    for drop in ["thinking","output_config","context_management","metadata"]:
        b = copy.deepcopy(cc); b.pop(drop); call(f"msg-cc-no-{drop}", "/v1/messages", b)
    b = copy.deepcopy(cc); b["messages"] = b["messages"][:1]; call("msg-cc-no-system-role", "/v1/messages", b)
    b = copy.deepcopy(cc); b["max_tokens"] = 1024; call("msg-cc-max1024", "/v1/messages", b)

if which in ("all","messages2"):
    rt = copy.deepcopy(cc); rt["thinking"]={"type":"enabled","budget_tokens":2000}
    rt["messages"] = [cc["messages"][0],
      {"role":"assistant","content":[{"type":"thinking","thinking":"I should read it.","signature":""},
                                     {"type":"tool_use","id":"toolu_01","name":"Read","input":{"file_path":"/etc/hosts"}}]},
      {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01","content":"127.0.0.1 localhost\n::1 localhost"}]}]
    call("msg-roundtrip", "/v1/messages", rt)
    b = copy.deepcopy(rt); b["messages"][2]["content"][0]["content"]=[{"type":"text","text":"127.0.0.1 localhost"}]
    call("msg-roundtrip-blocks", "/v1/messages", b)
    b = copy.deepcopy(cc); b["max_tokens"]=60; call("msg-lengthcut", "/v1/messages", b)
    b = copy.deepcopy(cc); b["max_tokens"]=60; b["stream"]=False; call("msg-lengthcut-nostream", "/v1/messages", b)
    b = copy.deepcopy(cc); b.pop("stream"); b.pop("max_tokens"); call("msg-count-tokens", "/v1/messages/count_tokens", b)

SHELL = {"type":"function","name":"shell","description":"Runs a shell command.","strict":False,
         "parameters":{"type":"object","properties":{"command":{"type":"array","items":{"type":"string"}},"workdir":{"type":"string"}},"required":["command"],"additionalProperties":False}}
PATCH = {"type":"custom","name":"apply_patch","description":"Use apply_patch to edit files. This is a FREEFORM tool.",
         "format":{"type":"grammar","syntax":"lark","definition":"start: begin_patch hunk+ end_patch\nbegin_patch: \"*** Begin Patch\" LF\nend_patch: \"*** End Patch\" LF?\nhunk: /(.+\\n)+/\n%import common.LF"}}
WEB = {"type":"web_search","external_web_access":False}
NS = {"type":"namespace","name":"mcp__fs","description":"File tools","tools":[{"type":"function","name":"list","description":"List a dir","strict":False,"parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}]}
codex = {"model":"m","stream":True,
  "input":[{"type":"message","role":"developer","content":[{"type":"input_text","text":"You are Codex, a coding agent. Use tools."}]},
           {"type":"message","role":"user","content":[{"type":"input_text","text":"List the files in /tmp using the shell tool."}]}],
  "tools":[SHELL], "tool_choice":"auto","parallel_tool_calls":False,
  "reasoning":{"effort":"medium","summary":"auto"},"store":False,"include":["reasoning.encrypted_content"],
  "prompt_cache_key":"0193-session","text":{"verbosity":"medium"}}
if which in ("all","responses"):
    call("resp-codex-function", "/v1/responses", codex)
    for name, t in [("custom",PATCH),("web_search",WEB),("namespace",NS)]:
        b = copy.deepcopy(codex); b["tools"]=[SHELL,t]; call(f"resp-codex-plus-{name}", "/v1/responses", b)
    b = copy.deepcopy(codex); b["reasoning"]=None; call("resp-codex-reasoning-null", "/v1/responses", b)
    rt = copy.deepcopy(codex)
    rt["input"] += [{"type":"reasoning","summary":[],"encrypted_content":None,"content":None},
                    {"type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"command\":[\"ls\",\"/tmp\"]}"},
                    {"type":"function_call_output","call_id":"call_1","output":"a.txt\nb.txt"}]
    call("resp-roundtrip-function", "/v1/responses", rt)
    rt2 = copy.deepcopy(codex); rt2["tools"]=[SHELL,PATCH]
    rt2["input"] += [{"type":"custom_tool_call","call_id":"call_2","name":"apply_patch","input":"*** Begin Patch\n*** Add File: a.txt\n+hi\n*** End Patch\n"},
                     {"type":"custom_tool_call_output","call_id":"call_2","output":"Done!"}]
    call("resp-roundtrip-custom", "/v1/responses", rt2)

if which in ("all","responses2"):
    fc = [{"type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"command\":[\"ls\",\"/tmp\"]}"},
          {"type":"function_call_output","call_id":"call_1","output":"a.txt\nb.txt"}]
    for name, reasoning in [("no-reasoning", []),
                            ("reasoning-no-content", [{"type":"reasoning","summary":[],"encrypted_content":None}]),
                            ("reasoning-content", [{"type":"reasoning","summary":[],"content":[{"type":"reasoning_text","text":"I will list /tmp."}],"encrypted_content":None}]),
                            ("reasoning-summary", [{"type":"reasoning","summary":[{"type":"summary_text","text":"List /tmp."}],"encrypted_content":None}])]:
        b = copy.deepcopy(codex); b["input"] += reasoning + fc; call(f"resp-rt-{name}", "/v1/responses", b)
    b = copy.deepcopy(codex); b["input"] += [{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Listing."}]}] + fc
    call("resp-rt-assistant-msg", "/v1/responses", b)
    b = copy.deepcopy(codex); b["max_output_tokens"] = 40; call("resp-lengthcut", "/v1/responses", b)
    b = copy.deepcopy(codex); b["tools"] = [SHELL, PATCH]
    b["input"][1]["content"][0]["text"] = "Create a file a.txt containing hi, using the apply_patch tool."
    call("resp-custom-only-ask", "/v1/responses", b)

if which in ("all","chat"):
    ct = {"type":"function","function":{"name":"read_file","description":"Read a file.","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}
    chat = {"model":"m","stream":True,"stream_options":{"include_usage":True},"tools":[ct],"tool_choice":"auto",
            "messages":[{"role":"system","content":"You are a coding agent. Use tools."},{"role":"user","content":"Read /etc/hosts with read_file."}]}
    call("chat-tool", "/v1/chat/completions", chat)
    b = copy.deepcopy(chat); b["messages"] += [
        {"role":"assistant","content":None,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"/etc/hosts\"}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":"127.0.0.1 localhost"}]
    call("chat-roundtrip", "/v1/chat/completions", b)
    b = copy.deepcopy(chat); b["max_tokens"]=40; call("chat-lengthcut", "/v1/chat/completions", b)
    b = copy.deepcopy(chat); b["max_tokens"]=40; b["stream"]=False; b.pop("stream_options"); call("chat-lengthcut-nostream", "/v1/chat/completions", b)

if which in ("all","responses3"):
    fc = [{"type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"command\":[\"ls\",\"/tmp\"]}"},
          {"type":"function_call_output","call_id":"call_1","output":"a.txt\nb.txt"}]
    b = copy.deepcopy(codex); b["input"] += [{"type":"reasoning","summary":[],"content":[],"encrypted_content":None}] + fc
    call("resp-rt-reasoning-empty-content", "/v1/responses", b)
    b = copy.deepcopy(codex); b["max_output_tokens"] = 40; b["stream"] = False; call("resp-lengthcut-nostream", "/v1/responses", b)
