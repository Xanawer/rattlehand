"""Can a curl child stream chunked events, keep the key off its command line, and be cancelled from another thread?"""
import http.server, json, os, pathlib, subprocess, tempfile, threading, time

KEY, EVENTS, GAP = "test-key-not-real", 5, 0.4
seen = {}

class Fake(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_POST(self):
        seen["auth"] = self.headers.get("Authorization")
        seen["curlrc"] = self.headers.get("X-From-Curlrc")
        seen["body"] = self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        try:
            for i in range(EVENTS):
                data = f"data: {i}\n\n".encode()
                self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data)); self.wfile.flush()
                time.sleep(GAP)
            self.wfile.write(b"0\r\n\r\n")
        except OSError:
            seen["server_saw_disconnect"] = True

server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fake)
threading.Thread(target=server.serve_forever, daemon=True).start()
url = f"http://127.0.0.1:{server.server_port}/v1"
body = json.dumps({"input": "hé"}, ensure_ascii=False).encode()

def run(cancel_after=None, flags=("-q",)):
    with tempfile.TemporaryDirectory() as tmp:
        pathlib.Path(tmp, ".curlrc").write_text('header = "X-From-Curlrc: 1"\n')
        path = pathlib.Path(tmp, "body.json"); path.write_bytes(body)
        p = subprocess.Popen(["curl", *flags, "--silent", "--show-error", "--no-buffer", "--noproxy", "*", "--config", "-",
                              "--data-binary", f"@{path}", "--dump-header", "-", url],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             env={**os.environ, "HOME": tmp, "CURL_HOME": tmp})
        p.stdin.write(f'header = "Authorization: Bearer {KEY}"\nheader = "Expect:"\n'.encode()); p.stdin.close()
        start, times, args = time.monotonic(), [], ""
        for line in p.stdout:
            if line.startswith(b"data:"):
                times.append(time.monotonic() - start)
                args = args or subprocess.run(["ps", "-o", "command=", "-p", str(p.pid)], capture_output=True, text=True).stdout
                if cancel_after == len(times):
                    threading.Thread(target=p.kill).start(); killed = time.monotonic()
        code = p.wait()
        return times, args, code, (time.monotonic() - killed) if cancel_after else None

times, args, code, _ = run()
print("events", len(times), "arrival times", [round(t, 2) for t in times], "exit", code)
print("streamed as sent:", len(times) == EVENTS and times[-1] - times[0] > GAP * (EVENTS - 2))
print("key reached server:", seen["auth"] == f"Bearer {KEY}", "| body intact:", seen["body"] == body)
with_q = seen["curlrc"]; run(cancel_after=1, flags=())
print(".curlrc ignored with -q:", with_q is None, "| control without -q reads it:", seen["curlrc"] == "1")
print("curl visible in ps:", "curl" in args, "| key visible in ps:", KEY in args)
times, _, code, lag = run(cancel_after=2)
print("cancelled after", len(times), "events, exit", code, "reader freed in", round(lag, 3), "s")
