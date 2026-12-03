import json, sys, copy, urllib.request, urllib.error
U, T, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
D = "docs/facts/raw-20261203-conformance/"
def call(name, body):
    req = urllib.request.Request(U + "/v1/responses", data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {T}", "content-type": "application/json"}, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=180) as r: st, txt = r.status, r.read().decode()
    except urllib.error.HTTPError as e: st, txt = e.code, e.read().decode()
    open(f"{OUT}/{name}.req.json","w").write(json.dumps(body, indent=1)); open(f"{OUT}/{name}.resp.txt","w").write(txt)
    last = None
    for l in txt.splitlines():
        if l.startswith("data: "):
            d = json.loads(l[6:])
            if d.get("type") == "response.completed": last = d["response"]
    print("---", name, st, txt[:200] if st != 200 else "")
    if last:
        print("   in", last["usage"]["input_tokens"])
        for o in last["output"]:
            print("   ", o["type"], o.get("name",""), (o.get("arguments") or "")[:300])
body = json.load(open(D + "resp-custom-only-ask.req.json")); body["temperature"] = 0
patch = next(t for t in body["tools"] if t["type"] == "custom")
fn = {"type":"function","name":patch["name"],
      "description": patch["description"] + "\n\nPut the complete tool input in the `input` string. It must follow this Lark grammar:\n" + patch["format"]["definition"],
      "strict": False,
      "parameters":{"type":"object","properties":{"input":{"type":"string","description":"The raw tool input."}},"required":["input"],"additionalProperties":False}}
b = copy.deepcopy(body); b["tools"] = [t if t["type"] != "custom" else fn for t in b["tools"]]
call("adapt-custom-as-function", b)
rt = json.load(open(D + "resp-roundtrip-custom.req.json")); rt["temperature"] = 0
rt["tools"] = [t if t["type"] != "custom" else fn for t in rt["tools"]]
items = []
for it in rt["input"]:
    if it["type"] == "custom_tool_call":
        items.append({"type":"function_call","call_id":it["call_id"],"name":it["name"],"arguments":json.dumps({"input": it["input"]})})
    elif it["type"] == "custom_tool_call_output":
        items.append({"type":"function_call_output","call_id":it["call_id"],"output":it["output"]})
    else: items.append(it)
rt["input"] = items
call("adapt-roundtrip-custom", rt)
