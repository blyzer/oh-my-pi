"""Leak test: run the harness against the local stub with FAKE keys, then search every output for them."""
import json, os, random, subprocess, sys, time, urllib.request, glob, shutil

HERE = os.path.dirname(os.path.abspath(__file__))
FAKE_A = "sk" + "-ant-" + "api03-FAKE" + "".join(random.choice("abcdefghijklmnopqrstuvwxyz0123456789") for _ in range(40))
FAKE_G = "AI" + "zaSy" + "FAKE" + "".join(random.choice("abcdefghijklmnopqrstuvwxyz0123456789") for _ in range(30))
PORT = 18074
OUT = os.environ.get("LEAK_OUT", "/tmp/adr0074-s0/dryrun")
shutil.rmtree(OUT, ignore_errors=True)
env = dict(os.environ, ANTHROPIC_API_KEY=FAKE_A, GEMINI_API_KEY=FAKE_G)
logs = []
def run(extra, echo, tag):
    stub = subprocess.Popen([sys.executable, os.path.join(HERE, "stub_server.py"), str(PORT), FAKE_A, FAKE_G] + (["--echo-errors"] if echo else []), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1.0)
    out = os.path.join(OUT, tag)
    r = subprocess.run([sys.executable, os.path.join(HERE, "run.py"), "run", "--dry-run", "--stub-base", "http://127.0.0.1:%d" % PORT, "--out", out,
                        "--tasks", "C1,D1,S1,M2", "--arms", "A0,A1,A1s,A2", "--reps", "2"] + extra, env=env, capture_output=True, text=True)
    stats = json.load(urllib.request.urlopen("http://127.0.0.1:%d/__stats" % PORT))
    stub.terminate()
    open(os.path.join(OUT, tag + ".stdout.txt"), "w").write(r.stdout + "\n--stderr--\n" + r.stderr)
    print(tag, "exit", r.returncode, "stub stats", json.dumps(stats))
    return stats
os.makedirs(OUT, exist_ok=True)
s1 = run([], True, "scrub_on_hostile_stub_anthropic_judge")
s2 = run(["--no-scrub"], False, "scrub_off_clean_stub_anthropic_judge")
s3 = run(["--judge-backend", "gemini", "--judge-model", "gemini-3.6-flash"], True, "scrub_on_hostile_stub_gemini_judge")
bad = 0
for path in glob.glob(OUT + "/**/*", recursive=True):
    if os.path.isfile(path):
        data = open(path, errors="replace").read()
        for name, val in (("anthropic", FAKE_A), ("gemini", FAKE_G), ("anthropic-prefix", FAKE_A[:14]), ("gemini-prefix", FAKE_G[:10])):
            if val in data:
                print("LEAK:", name, "found in", path); bad += 1
print("files searched:", len([p for p in glob.glob(OUT + "/**/*", recursive=True) if os.path.isfile(p)]), "leaks:", bad)
ok = bad == 0 and s1["anthropic_key_ok"] > 0 and s1["anthropic_key_bad"] == 0 and s1["errors_echoed"] > 0 and s3["gemini_key_ok"] > 0 and s3["gemini_key_bad"] == 0
print("RESULT", "PASS" if ok else "FAIL")
