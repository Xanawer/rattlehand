"""Runs experiment 2 and checks what the program did from outside: in /proc, and on the server's side.

Usage: python3 -I run.py PATH_OF_rattlehand_probe
"""
import http.server
import os
import pathlib
import ssl
import subprocess
import sys
import tempfile
import threading
import time

probe = os.path.abspath(sys.argv[1])
KEY = "sk-probe-1234567890"
EVENTS, GAP = 6, 0.25
folder = pathlib.Path(tempfile.mkdtemp())
failures = 0


def check(name: str, passed: bool, detail: object = "") -> None:
    global failures
    failures += not passed
    print(f"{'pass' if passed else 'FAIL'}  {name}" + (f"  ({detail})" if detail != "" else ""), flush=True)


def alive(pid: int) -> bool:
    """A zombie isn't alive: it only waits for its parent to read its status."""
    try:
        return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] not in "ZX"
    except (FileNotFoundError, ProcessLookupError):
        return False


def run(*words: str, home: pathlib.Path = folder) -> list[str]:
    env = {**os.environ, "PROBE_KEY": KEY, "HOME": str(home)}
    return subprocess.run([probe, *words], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=60).stdout.decode("utf-8", "replace").splitlines()


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self) -> None:
        state = self.server.state
        state["body"] = self.rfile.read(int(self.headers["Content-Length"]))
        state["key"] = self.headers["Authorization"]
        if self.path == "/refuse":
            self.send_response(401)
            self.send_header("Content-Length", "13")
            self.end_headers()
            self.wfile.write(b'{"error":"no"}'[:13])
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        state["processes"] = b" ".join(p.read_bytes() for p in readable("/proc/[0-9]*/cmdline"))
        try:
            for i in range(EVENTS):
                # Each event comes in two chunks, cut in the middle of a character.
                data = f"event: tick\r\ndata: {i} é\r\n\r\n".encode()
                cut = data.index(b"\xc3") + 1
                state["sent"].append(time.monotonic())
                for part in (data[:cut], data[cut:]):
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(part), part))
                    self.wfile.flush()
                time.sleep(GAP)
            self.wfile.write(b"0\r\n\r\n")
        except OSError:
            state["dropped"] = time.monotonic()

    def log_message(self, *_: object) -> None:
        pass


def readable(pattern: str):
    for path in pathlib.Path("/").glob(pattern[1:]):
        try:
            path.read_bytes()
            yield path
        except OSError:
            pass


def serve(tls: bool) -> http.server.ThreadingHTTPServer:
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.state = {"sent": []}
    server.handle_error = lambda *_: None
    if tls:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(folder / "cert.pem", folder / "key.pem")
        server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


# Processes
child = subprocess.Popen([probe, "bash"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
pid = int(child.stdout.readline().split()[1])
leader, background, leader_session, background_session, own_session = map(int, child.stdout.readline().split()[1:])
check("bash leads a session of its own", pid == leader == leader_session != own_session, f"session {leader_session}, ours {own_session}")
check("its background child is in that session", background_session == leader and background != leader)
check("both live before the kill", alive(leader) and alive(background))
child.stdin.write("\n")
child.stdin.close()
ended = child.stdout.read().strip()
child.wait(20)
check("the kill ended bash", ended.startswith("ended signal 9"), ended)
time.sleep(0.05)
check("and its background child, though both ignore SIGTERM", not alive(leader) and not alive(background))

got = run("output", "yes | head -1; echo ${PIPESTATUS[0]}")
check("SIGPIPE ends a program in a pipe", got == ["y", "141", "exit 0"], got)
got = run("output", "ls /proc/self/fd; grep -E 'SigBlk|SigIgn' /proc/self/status; exit 3")
check("a program gets only the three streams, no blocked and no ignored signal, and its status is read",
      got[:3] == ["0", "1", "2"] and len(got) == 7 and all(int(line.split()[1], 16) == 0 for line in got[4:6]) and got[6] == "exit 3", got)
got = run("missing")
check("a missing program is an error", got == ["refused: NotFound Some(2)"], got)
got = run("many")
check("320 starts from 8 threads", got == ["320 of 320 right"], got)

# Streaming
home = folder / "home"
home.mkdir()
(home / ".curlrc").write_text('proxy = "http://127.0.0.1:9"\n')
subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", folder / "key.pem", "-out",
                folder / "cert.pem", "-days", "2", "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost"],
               check=True, stderr=subprocess.DEVNULL)
trap = subprocess.run(["curl", "-sS", "--max-time", "5", "http://127.0.0.1:1/"], env={**os.environ, "HOME": str(home)}, stderr=subprocess.PIPE)
check("(the test's .curlrc does work without -q)", b"port 9" in trap.stderr, trap.stderr.decode().strip())

for tls in (False, True):
    scheme = "https" if tls else "http"
    server = serve(tls)
    url = f"{scheme}://localhost:{server.server_port}/"
    certificate = str(folder / "cert.pem") if tls else "-"
    begun = time.monotonic()
    got = run("stream", url, certificate, "0", home=home)
    events = [line.split(" ", 3) for line in got if line.startswith("event ")]
    check(f"{scheme}: every event, whole", [e[2:] for e in events] == [["tick", f"{i} é"] for i in range(EVENTS)] and got[-1].endswith("exit 0"), got[-1])
    # The clocks differ by a constant, so compare the gaps between events with the gaps between sends.
    at, sent = [int(e[1]) / 1000 for e in events], server.state["sent"]
    late = max((abs((a - at[0]) - (s - sent[0])) for a, s in zip(at, sent)), default=9)
    check(f"{scheme}: each arrives when it is sent", len(at) == EVENTS and late < GAP / 2, f"at most {late * 1000:.0f} ms apart")
    check(f"{scheme}: the server got the key and the body",
          server.state["key"] == f"Bearer {KEY}" and server.state["body"] == b'{"stream": true}')
    check(f"{scheme}: the key is in no process's arguments",
          KEY.encode() not in server.state["processes"] and b"--data-binary" in server.state["processes"])
    server.state["sent"] = []
    got = run("stream", url, certificate, "2", home=home)
    words = [line for line in got if line.startswith("cancelled")]
    pid = int(got[0].split()[1])
    check(f"{scheme}: another thread cancels after 2 events",
          len(words) == 1 and int(words[0].split()[-3]) < 100 and got[-1].endswith("signal 9") and not alive(pid)
          and len([line for line in got if line.startswith("event ")]) == 2, words and words[0])
    got = run("stream", url + "refuse", certificate, "0", home=home)
    check(f"{scheme}: a refusal gives curl's status and the server's words", got[-1].endswith("exit 22") and "error" in " ".join(got), got[1:])
    server.shutdown()
server = serve(True)
got = run("stream", f"https://localhost:{server.server_port}/", "-", "0")
check("https: an unknown certificate is refused, and nothing is sent", got[-1].endswith("exit 60") and "key" not in server.state, got[-1])
check("no body file is left", not list(pathlib.Path(tempfile.gettempdir()).glob("probe-*.json")))
print(f"{failures} failed")
sys.exit(1 if failures else 0)
