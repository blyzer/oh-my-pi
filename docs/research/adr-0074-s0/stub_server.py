"""Local stub of the two APIs for the harness dry run. It never sees a real key.
It checks that the expected fake key arrives in the right header, and (with --echo-errors) answers some requests with an
error whose message echoes the request headers, to prove the harness scrubs it."""
import json, re, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

FAKE_ANTHROPIC = sys.argv[2]
FAKE_GEMINI = sys.argv[3]
ECHO = "--echo-errors" in sys.argv
STATS = dict(anthropic_key_ok=0, anthropic_key_bad=0, gemini_key_ok=0, gemini_key_bad=0, beta_seen=0, requests=0, errors_echoed=0)
LOCK = threading.Lock()
N = dict(a=0, g=0)

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, code, obj):
        raw = json.dumps(obj).encode()
        self.send_response(code); self.send_header("content-type", "application/json"); self.send_header("content-length", str(len(raw))); self.end_headers(); self.wfile.write(raw)
    def do_GET(self):
        if self.path == "/__stats":
            return self.send(200, STATS)
        if self.path.startswith("/v1/models"):
            ok = self.headers.get("x-api-key") == FAKE_ANTHROPIC
            return self.send(200, {"data": [{"id": "claude-sonnet-5-5"}, {"id": "claude-opus-5-5"}]}) if ok else self.send(401, {"type": "error", "error": {"type": "authentication_error", "message": "bad key"}})
        if self.path.startswith("/v1beta/models"):
            return self.send(200, {"models": [{"name": "models/gemini-3.8-flash", "supportedGenerationMethods": ["generateContent"]}]})
        self.send(404, {})
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        with LOCK:
            STATS["requests"] += 1
        hdrs = {k.lower(): v for k, v in self.headers.items()}
        if self.path == "/v1/messages":
            with LOCK:
                N["a"] += 1; n = N["a"]
                if hdrs.get("x-api-key") == FAKE_ANTHROPIC: STATS["anthropic_key_ok"] += 1
                else: STATS["anthropic_key_bad"] += 1
                if hdrs.get("anthropic-beta"): STATS["beta_seen"] += 1
            if ECHO and n % 4 == 0:
                with LOCK: STATS["errors_echoed"] += 1
                return self.send(400, {"type": "error", "error": {"type": "invalid_request_error", "message": "debug dump " + json.dumps(hdrs)}})
            if n % 7 == 0:
                return self.send(529, {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})
            tools = body.get("tools")
            resumed = body["messages"][-1]["role"] == "assistant"
            if tools and n % 5 == 2 and not resumed:
                return self.send(200, {"stop_reason": "pause_turn", "content": [{"type": "server_tool_use", "id": "srvtoolu_1", "name": "advisor", "input": {}}],
                                       "usage": {"input_tokens": 300, "output_tokens": 20, "iterations": [{"type": "message", "input_tokens": 300, "output_tokens": 20}]}})
            if not tools and "Claims:" in json.dumps(body["messages"]):
                k = len(re.findall(r"\\n\d+\. ", json.dumps(body["messages"]).split("Claims:")[1].split("Candidate answer:")[0]))
                return self.send(200, {"stop_reason": "end_turn", "content": [{"type": "text", "text": json.dumps({"claims": [{"n": i + 1, "met": i % 2 == 0, "evidence": ""} for i in range(k)]})}], "usage": {"input_tokens": 900, "output_tokens": 80}})
            text = "```python\nclass X:\n    pass\n```\nThe cause is the clock.\nROOT_CAUSE_ID: issuer_node_clock_fast"
            if tools:
                it = [{"type": "message", "input_tokens": 300, "output_tokens": 30}, {"type": "advisor_message", "model": tools[0]["model"], "input_tokens": 900, "output_tokens": 600}, {"type": "message", "input_tokens": 1400, "output_tokens": 400}]
                return self.send(200, {"stop_reason": "end_turn", "content": [{"type": "server_tool_use", "id": "srvtoolu_2", "name": "advisor", "input": {}}, {"type": "advisor_tool_result", "tool_use_id": "srvtoolu_2", "content": {"type": "advisor_redacted_result", "encrypted_content": "AAAA"}}, {"type": "text", "text": text}],
                                       "usage": {"input_tokens": 1700, "output_tokens": 430, "iterations": it}})
            return self.send(200, {"stop_reason": "end_turn", "content": [{"type": "text", "text": text}], "usage": {"input_tokens": 700, "output_tokens": 300}})
        m = re.match(r"/v1beta/models/(.+):generateContent", self.path)
        if m:
            with LOCK:
                N["g"] += 1; n = N["g"]
                if hdrs.get("x-goog-api-key") == FAKE_GEMINI: STATS["gemini_key_ok"] += 1
                else: STATS["gemini_key_bad"] += 1
            if ECHO and n % 6 == 0:
                with LOCK: STATS["errors_echoed"] += 1
                return self.send(403, {"error": {"status": "PERMISSION_DENIED", "message": "debug dump " + json.dumps(hdrs)}})
            prompt = body["contents"][0]["parts"][0]["text"]
            seg = prompt.split("Claims:")[1].split("Candidate answer:")[0]
            k = len(re.findall(r"^\d+\. ", seg, re.M))
            claims = [{"n": i + 1, "met": i % 2 == 0, "evidence": ""} for i in range(k)]
            return self.send(200, {"candidates": [{"content": {"parts": [{"text": json.dumps({"claims": claims})}]}}], "usageMetadata": {"promptTokenCount": 900, "candidatesTokenCount": 80, "thoughtsTokenCount": 120}})
        self.send(404, {})

if __name__ == "__main__":
    srv = ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H)
    srv.serve_forever()
