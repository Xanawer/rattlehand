#!/usr/bin/env python3
"""Runs the same scripted conversations through Python's Freehand and through Rattlehand, and compares what they did.

    python3 tests/oracle.py PROGRAM FREEHAND [-k WORD] [-j JOBS] [--keep DIR]

PROGRAM is the built `rattlehand`, FREEHAND a checkout of the pinned Freehand. Both programs work in the same folder,
one after the other, against a scripted model server on the same port. Everything they leave behind is compared as
text: each request as it was received, every file of the session, the exit code and what they printed. Only times, IDs
and the version are masked, by the patterns in MASKS. The trace is compared by what it says, since its hashes cover the
session's ID, and each side's hashes are checked with Freehand's own reader. The few texts that differ on purpose are
in KNOWN.
"""
import argparse
import difflib
import hashlib
import importlib.util
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PRICING = {"input": 1e-5, "cached_input": 1e-6, "output": 5e-5}
NUMBER = r"-?\d+(?:\.\d+)?(?:e[+-]?\d+)?"
MASKS = [
    (re.compile(rf'("(?:ts|t0|elapsed_s|latency_s|model_latency_s|duration_s|throttle_wait_s|retry_at|wait_s)": ?)'
                rf'(-?\d+)(\.\d+)?(?:e[+-]?\d+)?'), lambda m: m[1] + ("<float>" if m[3] else "<int>")),
    (re.compile(r"\d+\.\d min elapsed"), "<n> min elapsed"),
    (re.compile(r"\b\d+\.\d+ ?s\b"), "<n>s"),
    (re.compile(r"\bafter \d+ ms\b"), "after <n> ms"),
    (re.compile(r"^\d\d:\d\d:\d\d ", re.M), "<time> "),
    (re.compile(r"(compaction-\d{4}-)[0-9a-f]{8}"), r"\1<id>"),
    (re.compile(r'("version": ?)"[\d.]+"'), r'\1"<version>"'),
    (re.compile(r'("src_hash": ?)"[0-9a-f]{64}"'), r'\1"<hash of the program>"'),
    # A hash of items that have times in their text.
    (re.compile(r'("compaction_usage": {\s*"count": ?\d+,\s*"prefix": ?)"[0-9a-f]{64}"'), r'\1"<hash>"'),
    (re.compile(r"\b(?:freehand|rattlehand)/\d+\.\d+\.\d+"), "<agent>"),
]
# What Rattlehand says differently on purpose: Python's words, as a pattern, and what stands there instead.
KNOWN = [
    # There is one program without options for these, and no /model.
    (r'with --api-key-env \(or (\\?)"api_key_env\1" in config\.json\)', r'in \1"api_key_env\1" (config.json)'),
    ("Pick another model with /model, or", "Pick another model, or"),
    # `curl` has its own words, and fewer classes, for what goes wrong on the network.
    ("RemoteDisconnected: Remote end closed connection without response", "Empty reply from server"),
    ("Remote end closed connection without response", "Empty reply from server"),
    (r"<urlopen error \[Errno 111\] Connection refused>",
     "Failed to connect to 127.0.0.1 port 1 after <n> ms: Couldn't connect to server"),
    (r"<urlopen error \[Errno -\d\] [\w ]+>", "Could not resolve host: api.openai.com"),
    ('"error_type":"RemoteDisconnected"', '"error_type":"URLError"'),
    # It has fewer providers and no sign-ins.
    (r"ValueError: (unknown provider .*), copilot", r"\1"),
    (r'"auth": "auto \| chatgpt \| .*"', '"auth": "auto | api_key | none: auto and api_key send the API key from '
     'api_key_env, or no Authorization header when there is none"'),
    # It reads the numbers of config.json before the first request, and names the one that is wrong.
    (r"(TypeError: int\(\) argument must be .*, not 'dict'|ValueError: invalid literal for int\(\) .*: 'many')",
     r"\1 (max_turns in config.json)"),
    ("max_turns= 1  reached", "max_turns=1 reached"),
    # It has no stack to print.
    (r"(?m)^Traceback \(most recent call last\):\n(?: .*\n|\n|During handling .*\n)*KeyboardInterrupt$",
     "interrupted (SIGINT)"),
    (r"(?m)^Traceback \(most recent call last\):\n(?: .*\n)*", ""),
]


# ---- the model server ------------------------------------------------------------------------------------------------ #
class Server:
    """Answers request k with script[k](handler, body, k) and keeps each request as it was received."""

    def __init__(self):
        self.script, self.requests = [], []
        self.lock = threading.Lock()
        server = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                with server.lock:
                    k = len(server.requests)
                    server.requests.append((self.path, dict(self.headers), raw))
                    step = server.script[k] if k < len(server.script) else ok(say("script exhausted"))
                try:
                    step(self, json.loads(raw), k)
                except (BrokenPipeError, ConnectionResetError):
                    pass

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()

    def play(self, *script):
        self.script, self.requests = list(script), []

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()


def send(handler, status, data, kind="application/json", headers=None):
    handler.send_response(status)
    handler.send_header("Content-Type", kind)
    handler.send_header("Content-Length", str(len(data)))
    for name, value in (headers or {}).items():
        handler.send_header(name, value)
    handler.end_headers()
    handler.wfile.write(data)


def stream(handler, events, cut=False):
    handler.send_response(200)
    handler.send_header("Content-Type", "text/event-stream")
    handler.end_headers()
    for event in events:
        handler.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
        handler.wfile.flush()
    if cut:
        handler.wfile.write(b'event: response.output_text.delta\ndata: {"type": "resp')


def response_events(resp):
    yield {"type": "response.created", "response": {"id": resp["id"], "status": "in_progress", "output": []}}
    for i, item in enumerate(resp["output"]):
        yield {"type": "response.output_item.added", "output_index": i, "item": {**item, "status": "in_progress"}}
        if item.get("type") == "message":
            for part in item.get("content", []):
                yield {"type": "response.output_text.delta", "output_index": i, "delta": part.get("text", "")}
        yield {"type": "response.output_item.done", "output_index": i, "item": item}
    yield {"type": "response." + ("incomplete" if resp["status"] == "incomplete" else "completed"),
           "response": {**resp, "output": []}}


def ok(*output, thinking=True, stop_after=None, usage=None, **fields):
    """A model response. With `stop_after`, the stream breaks off after that many events."""
    def step(handler, body, k):
        items = [item(body) if callable(item) else item for item in output]
        if thinking:
            items = [{"type": "reasoning", "id": f"rs{k}", "summary": [], "encrypted_content": f"enc{k}"}] + items
        resp = {"id": f"resp{k}", "status": "completed", "model": "fake", "output": items,
                "usage": {"input_tokens": 1000 + k, "input_tokens_details": {"cached_tokens": 900},
                          "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 20}, **(usage or {})},
                **fields}
        if not body.get("stream"):
            send(handler, 200, json.dumps(resp).encode())
        elif stop_after is None:
            stream(handler, response_events(resp))
        else:
            stream(handler, list(response_events(resp))[:stop_after], cut=True)
    return step


def fail(status, payload, **headers):
    data = payload.encode() if isinstance(payload, str) else json.dumps(payload).encode()
    kind = "text/html" if isinstance(payload, str) else "application/json"
    return lambda handler, body, k: send(handler, status, data, kind,
                                         {name.replace("_", "-"): value for name, value in headers.items()})


def events(*sent):
    return lambda handler, body, k: stream(handler, sent)


def hang_up(handler, body, k):
    handler.close_connection = True
    handler.connection.shutdown(2)


def bash(k, command, **args):
    return {"type": "function_call", "id": f"fc_{k}", "call_id": f"call_{k}", "name": "bash",
            "arguments": json.dumps({"command": command, **args})}


def say(text):
    return {"type": "message", "id": "msg1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}]}


# ---- one side of a case ---------------------------------------------------------------------------------------------- #
class Side:
    """One program in a case's folder: the case lays out a session, runs the program and may change files between."""

    def __init__(self, name, command, base, server, runtime):
        self.name, self.command, self.base, self.server, self.runtime = name, command, base, server, runtime
        self.url, self.seen = server.url, {}
        self.h, self.work, self.home = base / "session", base / "work", base / "home"
        self.runs = 0
        self.offline = False        # the requests never reach the server
        self.apart = False          # Python itself fails here: Rattlehand only has to go on to the end

    def session(self, *script, task="Create hello.txt containing hello.\n", **config):
        self.server.play(*script)
        for folder in (self.h, self.work, self.home):
            folder.mkdir(parents=True)
        (self.home / ".freehand").mkdir(mode=0o700)
        if self.name == "python":
            shutil.copytree(self.runtime, self.h / "src", ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copyfile(self.runtime.parent / "prompt.md", self.h / "prompt.md")
        if task is not None:
            (self.h / "task.md").write_text(task)
        settings = {"api_base": self.url, "model": "fake", "workdir": str(self.work), "bash_timeout_s": 20,
                    "api_key_env": None, "pricing_per_token": PRICING, **config}
        (self.h / "config.json").write_text(json.dumps(settings))
        (self.h / "log").mkdir()
        (self.h / ".state").mkdir()

    def configure(self, **changes):
        path = self.h / "config.json"
        path.write_text(json.dumps({**json.loads(path.read_text()), **changes}))

    def start(self, **env):
        clean = {"PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": str(self.home),
                 "FREEHAND_SESSION": str(self.h), "FREEHAND_HOME": str(self.home / ".freehand"),
                 "RATTLEHAND_HOME": str(self.home / ".freehand"), **env}
        return subprocess.Popen(self.command, cwd=self.h, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, env={k: v for k, v in clean.items() if v is not None})

    def finish(self, process, timeout=20):
        self.runs += 1
        try:
            out, err = process.communicate(timeout=timeout)
            code = process.returncode
        except subprocess.TimeoutExpired:
            process.kill()
            out, err = process.communicate()
            code = "timeout"
        self.seen[f"run {self.runs}"] = (f"exit {code}\n--- stdout\n{out.decode(errors='replace')}\n--- stderr\n"
                                         f"{err.decode(errors='replace')}")
        return code

    def run(self, **env):
        return self.finish(self.start(**env))

    def run_until(self, word, **env):
        """A run that is killed as soon as the log has this word."""
        process = self.start(**env)
        self.wait_for(lambda: word in (self.h / "log" / "harness.log").read_text())
        process.kill()
        return self.finish(process)

    def items(self):
        return json.loads((self.h / "transcript.json").read_text())["items"]

    def wait_for(self, condition, seconds=20):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                if condition():
                    return
            except (OSError, ValueError, KeyError):
                pass
            time.sleep(0.01)
        self.seen["wait"] = "the condition never held"

    def results(self, calltrace):
        """What to compare, by name, and what is wrong with this side alone."""
        wrong = []
        trace, state = calltrace.trace_dir(self.h), self.h / ".state"
        reader = calltrace.Reader(trace)
        sessions = [reader.body(n).get("prompt_cache_key") for n in reader.requests]
        whose = "<other>"
        if (state / "meta.json").exists():
            meta = json.loads((state / "meta.json").read_text())
            sessions.append(meta["session_id"])
            if meta["transcript_sha"] == hashlib.sha256((self.h / "transcript.json").read_bytes()).hexdigest():
                whose = "<of transcript.json>"
        sessions = list(dict.fromkeys(one for one in sessions if one))
        dashed = [re.sub(r"^(.{8})(.{4})(.{4})(.{4})(.{12})$", r"\1-\2-\3-\4-\5", one) for one in sessions]

        def mask(text):
            for i, (one, other) in enumerate(zip(sessions, dashed)):
                text = text.replace(one, f"<session {i}>").replace(other, f"<session {i}>")
            text = re.sub(r'("transcript_sha": ?)"[0-9a-f]{64}"', rf'\1"{whose}"', text)
            for pattern, put in MASKS:
                text = pattern.sub(put, text)
            for pattern, put in KNOWN if self.name == "python" else []:
                text = re.sub(pattern, put, text)
            return text

        seen = {name: mask(text) for name, text in self.seen.items()}
        for k, (path, headers, raw) in enumerate(self.server.requests):
            headers = {name.lower(): value for name, value in headers.items()}
            seen[f"request {k} headers"] = mask(path + "\n" + "\n".join(
                f"{name}: {'<length>' if name == 'content-length' else value}"
                for name, value in sorted(headers.items())))
            seen[f"request {k} body"] = mask(raw.decode())
        for path in sorted(self.base.rglob("*")):
            name = str(path.relative_to(self.base))
            if name.startswith("session/src") or trace in path.parents:
                continue
            kind = f"mode {path.lstat().st_mode & 0o7777:o}\n"
            if path.is_symlink():
                kind += f"link to {os.readlink(path)}"
            elif path.is_file():
                data = path.read_bytes()
                try:
                    kind += mask(data.decode())
                except UnicodeDecodeError:
                    kind += f"{len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()}"
            else:
                kind += "folder"
            seen[mask(name)] = kind
        if reader.requests:
            whole = {h: mask(json.dumps(value, ensure_ascii=False)) for h, value in reader.blobs.items()}
            sent = {hashlib.sha256(raw).hexdigest() for _, _, raw in self.server.requests}
            for n, record in reader.requests.items():
                if not reader.check(n):
                    wrong.append(f"trace request {n} does not match its hash")
                if record["sha"] not in sent and not self.offline:
                    wrong.append(f"trace request {n} is not what the server received")
            text = (trace / "requests.jsonl").read_text()
            lines = [re.sub(r'"([0-9a-f]{64})"', lambda m: whole.get(m[1], '"<sha>"'), mask(line))
                     for line in text.splitlines()]
            seen["trace"] = "\n".join(lines)
            seen["trace blobs"] = "\n".join(whole[json.loads(line)["h"]]
                                            for line in (trace / "blobs.jsonl").read_text().splitlines())
        return seen, wrong


# ---- the cases ------------------------------------------------------------------------------------------------------- #
CASES = {}


def case(function):
    CASES[function.__name__] = function
    return function


def cases(**variants):
    """One case for each keyword, which holds the arguments that the function gets."""
    def register(function):
        for name, args in variants.items():
            CASES[f"{function.__name__}[{name}]"] = lambda t, args=args: function(t, *args)
        return function
    return register


def python_script(*lines):
    return "\n".join(["python3 - <<'PY'", "import json, os", "from pathlib import Path",
                      "p = Path(os.environ['FREEHAND_SESSION']) / 'transcript.json'", *lines, "PY"])


def edit(*lines):
    return python_script("t = json.loads(p.read_text())", *lines, "p.write_text(json.dumps(t))")


@cases(streamed=(True,), whole=(False,))
def bash_then_reply(t, streamed):
    t.session(ok(say("Let me create the file."), bash(1, "echo hello > hello.txt && cat hello.txt && ls")),
              ok(say("hello.txt written")), stream=streamed)
    t.run()


@case
def several_calls_in_one_turn(t):
    t.session(ok(bash(1, "echo one; echo two >&2; exit 3"), bash(2, "pwd; echo $0; echo $FREEHAND_SESSION"),
                 bash(3, "true")), ok(say("done")))
    t.run()


@case
def max_turns_then_resume(t):
    t.session(*[ok(bash(k, f"echo {k}")) for k in range(1, 5)], ok(say("done")), max_turns=2)
    for _ in range(3):
        t.run()


@case
def new_task_after_the_end(t):
    t.session(ok(say("first answer")), ok(say("second answer")))
    t.run()
    t.run()


@cases(default=(None,), all_kept=({"ignore_default_excludes": True},), none=({"inherit": "none"},),
       core=({"inherit": "core", "set": {"ADDED": "yes", "MY_TOKEN": "named"}},),
       excluded=({"exclude": ["LANG*", "x*"], "set": {"PATH": "/usr/bin:/bin"}},),
       only=({"include_only": ["PATH", "x?z"], "ignore_default_excludes": True},))
def environment(t, policy):
    t.session(ok(bash(1, "/usr/bin/env -u _ | sort")), ok(say("done")), shell_environment_policy=policy)
    t.run(OPENAI_API_KEY="not-a-key", MY_TOKEN="not-a-token", db_secret="hidden", XYZ="x y z", xaz="a\nb",
          EMPTY="", UMLAUT="größe", LANGUAGE="de", USER="somebody")


@cases(key=("TEST_KEY",), unset=("OTHER_KEY",))
def api_key(t, name):
    t.session(ok(say("ok")), api_key_env=name)
    t.run(TEST_KEY="test-key-123")


@case
def long_and_odd_output(t):
    t.session(ok(bash(1, "python3 -c \"print('a' * 30000 + 'ü' * 30000)\"")),
              ok(bash(2, "printf 'x\\000y\\r\\nz\\r\\377\\376 \\303('")),
              ok(bash(3, "seq 1 20000")), ok(bash(4, "printf '😀%.0s' $(seq 1 300)")),
              ok(bash(5, "printf 'no newline'")), ok(say("done")))
    t.run()


@cases(small=(50,), odd=(51,), one=(1,), zero=(0,), negative=(-7,), text=("200",), fraction=(99.5,), none=(None,))
def truncation_limit(t, limit):
    t.session(ok(bash(1, "seq 1 200")), ok(bash(2, "echo short")), ok(say("done")), tool_output_max_chars=limit)
    t.run()


@case
def command_timeout(t):
    t.session(ok(bash(1, "echo early; sleep 30; echo late", timeout_s=1)),
              ok(bash(2, "(sleep 30; echo late) & echo parent", timeout_s=1)), ok(say("ok")))
    t.run()


@case
def background_command_goes_on(t):
    t.session(ok(bash(1, "nohup sleep 0.4 > /dev/null 2>&1 & echo started")), ok(bash(2, "sleep 0.1; echo next")),
              ok(say("ok")))
    t.run()


@case
def mistaken_tool_calls(t):
    def called(k, name, arguments):
        return {"type": "function_call", "id": f"fc_{k}", "call_id": f"call_{k}", "name": name, "arguments": arguments}
    wrong = ['{"command": "ec', '{"command": 5}', "[]", "", '{"timeout_s": 5}', '{"command": "echo hi", "extra": 1}',
             '{"command": "echo hi", "timeout_s": "soon"}', '{"command": "echo hi", "timeout_s": "5"}',
             '{"command": "echo hi", "timeout_s": 0}', '{"command": "echo hi", "timeout_s": -3}',
             '{"command": "echo hi", "timeout_s": 2.5}', '{"command": "echo hi", "timeout_s": true}',
             '{"command": "echo hi", "timeout_s": null}', '{"command": ""}', '{"command": "a\\u0000b"}',
             '{"command": "echo hi", "timeout_s": 1e400}', '{"command": "echo hi", "timeout_s": NaN}']
    t.session(ok(*[called(k, "bash", text) for k, text in enumerate(wrong)], called(90, "view_image", '{"path": "x"}')),
              ok(say("ok")))
    t.run()


@case
def half_a_surrogate_pair(t):
    """Python's program crashes at a command that it can't encode."""
    t.apart = True
    t.session(ok({**bash(1, ""), "arguments": '{"command": "echo \\ud800"}'}), ok(say("ok")))
    t.run()


@case
def workdir_cannot_be_made(t):
    t.session(ok(bash(1, "true")), ok(say("ok")))
    (t.base / "file").write_text("x")
    t.configure(workdir=str(t.base / "file" / "sub"))
    t.run()


@case
def reply_cut_by_the_output_limit(t):
    t.session(ok(say("half a"), status="incomplete", incomplete_details={"reason": "max_output_tokens"}),
              ok(say("whole answer")))
    t.run()


@cases(streamed=(True,), whole=(False,))
def empty_replies(t, streamed):
    t.session(ok(thinking=False), ok(), ok(say("")), ok(say("answer")), stream=streamed)
    t.run()


@case
def transcript_edits(t):
    t.session(ok(bash(1, "echo hello")), ok(bash(2, "echo dispensable")),
              ok(bash(3, edit("t['items'] = t['items'][:4] + [{'type': 'message', 'role': 'assistant', 'content': "
                              "[{'type': 'output_text', 'text': 'Stage two complete.'}]}]"))),
              ok(bash(4, edit("t['items'][0]['content'] = [{'type': 'input_text', 'text': 'shortened täsk'}]",
                              "t['extra'] = 1"))),
              ok(bash(5, edit("t['items'] = [i for i in t['items'] if i.get('type') != 'function_call_output']"))),
              ok(bash(6, edit("t['items'] = [i for i in t['items'] if i.get('type') != 'function_call']"))),
              ok(say("done")))
    t.run()


@cases(text=("echo 'not json' > \"$FREEHAND_SESSION/transcript.json\"",),
       empty=("> \"$FREEHAND_SESSION/transcript.json\"",), removed=("rm \"$FREEHAND_SESSION/transcript.json\"",),
       cut=("f=\"$FREEHAND_SESSION/transcript.json\"; head -c 200 \"$f\" > x; cp x \"$f\"; rm x",),
       list=("echo '[]' > \"$FREEHAND_SESSION/transcript.json\"",),
       no_items=("echo '{\"items\": []}' > \"$FREEHAND_SESSION/transcript.json\"",),
       wrong_items=("echo '{\"items\": [1, \"a\"]}' > \"$FREEHAND_SESSION/transcript.json\"",),
       bytes=("printf '{\"items\": [\"\\377\"]}' > \"$FREEHAND_SESSION/transcript.json\"",),
       same=(edit("pass"),), indented=(python_script("p.write_text(json.dumps(json.loads(p.read_text()), indent=1))"),))
def unusual_edits(t, command):
    t.session(ok(bash(1, "echo before")), ok(bash(2, command)), ok(bash(3, "echo after")), ok(say("ok")))
    t.run()


ORPHAN = {"code": "validation_error", "message": "No tool call found for function call output with call_id orphan."}


@cases(status=("status", False), failed=("failed", False), error=("error", False), status_resumed=("status", True),
       failed_resumed=("failed", True), error_resumed=("error", True))
def rejected_edit(t, way, resumed):
    reject = {"status": fail(400, {"error": ORPHAN}),
              "failed": events({"type": "response.failed", "response": {"status": "failed", "error": ORPHAN}}),
              "error": events({"type": "error", **ORPHAN})}[way]
    orphan = edit("t['items'] = t['items'][:1] + [{'type': 'function_call_output', 'call_id': 'orphan', "
                  "'output': 'invalid edit'}]")
    t.session(ok(bash(1, orphan)), reject, ok(say("recovered")), max_turns=1 if resumed else 4)
    if resumed:
        t.run()
        t.configure(max_turns=4)
    t.run()


VIEW_IMAGE = python_script("import base64", "t = json.loads(p.read_text())",
                           "data = base64.b64encode(Path('img.png').read_bytes()).decode()",
                           "t['items'].append({'type': 'message', 'role': 'user', 'content': [",
                           "    {'type': 'input_image', 'image_url': 'data:image/png;base64,' + data}]})",
                           "p.write_text(json.dumps(t))")
PNG = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" + (1400).to_bytes(4, "big") + (954).to_bytes(4, "big") + b"\x00" * 64


@case
def images_through_the_transcript(t):
    t.session(ok(bash(1, VIEW_IMAGE)), ok(bash(2, VIEW_IMAGE)), ok(say("seen")), ok(say("again")))
    (t.work / "img.png").write_bytes(PNG)
    t.run()
    t.run()


@case
def rejected_image(t):
    bad = {"error": {"message": "The image data you provided does not represent a valid image.",
                     "code": "invalid_value"}}
    t.session(ok(bash(1, VIEW_IMAGE)), fail(400, bad), ok(say("recovered")))
    (t.work / "img.png").write_bytes(PNG)
    t.run()


@cases(tool_call=(ok(bash(2, "true"), input_transformations=[
           {"type": "reasoning", "id": "rs0", "action": "removed", "reason": "prefix_mismatch"}]),),
       empty=(ok(thinking=False, input_transformations=[
           {"type": "reasoning", "id": "rs0", "action": "removed", "reason": "prefix_mismatch"}]),))
def reasoning_removed_by_the_service(t, second):
    t.session(ok(bash(1, edit("t['items'][0]['content'] = [{'type': 'input_text', 'text': 'shortened task'}]"))),
              second, ok(bash(3, "true")), ok(say("finished")), stream=False)
    t.run()


@case
def rejected_reasoning(t):
    t.session(ok(bash(1, "true")), fail(400, {"error": {"message": "The encrypted content enc0 could not be verified.",
                                                       "code": "invalid_encrypted_content"}}), ok(say("ok")))
    t.run()


@cases(server_error=(fail(500, {"error": {"message": "The server had an error", "type": "server_error"}}),),
       page=(fail(502, "<html><head><title>502 Bad Gateway</title></head><body>nginx</body></html>"),),
       wait=(fail(429, {"error": {"message": "Rate limit reached", "code": "rate_limit_exceeded"}}, Retry_After="0"),),
       overloaded=(events({"type": "response.failed", "response": {"status": "failed", "error": {
           "code": "server_is_overloaded", "message": "Our servers are currently overloaded."}}}),),
       cut=(ok(say("half"), stop_after=3),), cut_early=(ok(say("half"), stop_after=0),),
       not_json=(lambda handler, body, k: send(handler, 200, b"hello"),))
def one_failure_then_success(t, failure):
    t.session(ok(bash(1, "echo hi")), failure, ok(say("ok")))
    t.run()


@cases(unauthorized=(401, {"error": {"message": "Incorrect API key provided", "code": "invalid_api_key"}}),
       forbidden=(403, {"error": {"message": "Country not supported"}}),
       no_model=(404, {"error": {"message": "The model `fake` does not exist", "code": "model_not_found"}}),
       bad_request=(400, {"error": {"message": "Unknown parameter: 'x'.", "param": "x"}}),
       quota=(429, {"error": {"message": "You exceeded your current quota", "code": "insufficient_quota",
                              "type": "insufficient_quota"}}),
       usage_limit=(429, {"error": {"type": "usage_limit_reached", "message": "The usage limit has been reached",
                                    "resets_in_seconds": 3600}}),
       text=(400, "plain words"), nested=(400, {"error": {"message": 'litellm.APIError: {"error": {"message": '
                                                                      '"Your monthly quota is used up"}} failed'}}))
def lasting_failure(t, status, payload):
    t.session(ok(bash(1, "echo hi")), *[fail(status, payload)] * 9, request_max_retries=1)
    t.run()


@case
def dropped_connections(t):
    t.session(hang_up, ok(bash(1, "echo hi")), hang_up, ok(say("ok")))
    t.run()


@case
def refused_connection(t):
    t.session(unbounded_connection_retries=False, request_max_retries=1, stream_max_retries=1)
    t.configure(api_base="http://127.0.0.1:1")
    t.offline = True
    t.run()


@cases(known=("gpt-6-astra", None), prefixed=("gw-gpt-6-astra", None), pinned=("gw-gpt-6-astra", {"gw-": "team-a"}),
       unknown=("mystery", None))
def prices(t, model, accounts):
    t.session(ok(bash(1, "true")), ok(say("ok")), model=model, pricing_per_token=None, accounts=accounts,
              context_window=20000)
    t.run()


@case
def cost_limit(t):
    t.session(*[ok(bash(k, "true")) for k in range(9)], max_cost_usd=0.01)
    t.run()


@cases(effort=({"reasoning_effort": "low", "reasoning_summary": "auto"},),
       effort_off=({"reasoning_effort": None},), tier=({"service_tier": "priority"},),
       no_cache_key=({"prompt_cache_key": False},), one_by_one=({"parallel_tool_calls": False},),
       forget=({"keep_reasoning_items": False},), capped=({"max_output_tokens": 5000},),
       quiet=({"status_line": False},), updates=({"progress_updates": True},),
       sol=({"model": "gpt-6.1-sol", "reasoning_effort": "xhigh"},))
def settings(t, config):
    t.session(ok(bash(1, "true")), ok(bash(2, "echo hi")), ok(say("ok")), **config)
    t.run()


@case
def reasoning_summaries(t):
    summary = {"type": "reasoning", "id": "rs9", "encrypted_content": "enc9", "summary": [
        {"type": "summary_text", "text": "**Checking the tests**\n\nThey pass."},
        {"type": "summary_text", "text": "**Done**"}]}
    t.session(ok(summary, bash(1, "true"), thinking=False), ok(summary, say("ok"), thinking=False),
              reasoning_summary="auto")
    t.run()


@cases(turns_type=({"max_turns": {"invalid": "type"}},), provider=({"provider": "other"},),
       timeout_text=({"bash_timeout_s": "20"},), retries=({"request_max_retries": 1000},),
       turns_text=({"max_turns": " 1 "},), window_text=({"context_window": "200000"},),
       cost_text=({"max_cost_usd": "0.001"},), turns_word=({"max_turns": "many"},), unknown_key=({"no_such_key": 1},))
def unusual_config(t, config):
    t.session(ok(bash(1, "echo hi")), ok(say("ok")), **config)
    t.run()


@case
def compaction_config_of_the_wrong_type(t):
    t.session(compaction="yes")
    t.offline = True
    t.run_until("retrying in")


@cases(config_text=("config.json", "not json"), config_list=("config.json", "[]"), config_gone=("config.json", None),
       prompt_gone=("prompt.md", None), task_gone=("task.md", None), task_empty=("task.md", ""),
       task_odd=("task.md", "  größe\r\nzwei\n\n"), prompt_other=("prompt.md", "Be brief. {image_part} {other} {{x}}"))
def files_at_the_start(t, name, text):
    t.session(ok(say("ok")))
    if text is None:
        (t.h / name).unlink()
    else:
        (t.h / name).write_text(text, newline="")
    if name == "config.json":
        # The settings are the default ones, so this asks the real service, which isn't there in the container.
        t.offline = True
        t.run_until("retrying in")
    else:
        t.run()


@case
def compaction_at_the_threshold(t):
    t.session(ok(bash(1, "seq 1 4000"), usage={"input_tokens": 9000}),
              ok(bash(2, "seq 1 4000"), usage={"input_tokens": 19500}),
              ok(say("## Goal\nCount.\n\n## Progress\nHalf."), usage={"input_tokens": 15000}),
              ok(bash(3, "echo more"), usage={"input_tokens": 5000}), ok(say("done")), context_window=30000,
              compaction={"enabled": True, "reserve_tokens": 12000, "keep_recent_tokens": 2000})
    t.run()


@case
def compaction_after_an_overflow(t):
    over = {"error": {"code": "context_length_exceeded",
                      "message": "Your input exceeds the context window of this model."}}
    t.session(ok(bash(1, "seq 1 4000")), ok(bash(2, "seq 1 4000")), fail(400, over), ok(say("A summary.")),
              ok(say("done")), context_window=100000,
              compaction={"enabled": True, "reserve_tokens": 12000, "keep_recent_tokens": 2000})
    t.run()


@case
def killed_during_a_command(t):
    t.session(ok(bash(1, "echo begun; touch begun; sleep 2")), ok(say("ok")))
    process = t.start()
    t.wait_for((t.work / "begun").exists)
    process.kill()
    t.finish(process)
    t.run()


@case
def interrupted_during_a_command(t):
    t.session(ok(bash(1, "echo begun; touch begun; sleep 30")), ok(say("ok")))
    process = t.start()
    t.wait_for((t.work / "begun").exists)
    time.sleep(0.1)
    process.send_signal(signal.SIGINT)
    t.finish(process)
    t.run()


# ---- comparing ------------------------------------------------------------------------------------------------------- #
def spread(text):
    """One-line JSON on several lines, so that a difference shows by itself."""
    return re.sub(r'((?:[\[{,]) ?)(?=["{\[])', "\\1\n", text).splitlines()


def differences(name, python, ours):
    if python is None or ours is None:
        return [f"{name}: only {'Rattlehand' if python is None else 'Python'} has it", *spread(ours or python)[:12]]
    if python == ours:
        return []
    lines = list(difflib.unified_diff(spread(python), spread(ours), "python", "rattlehand", lineterm="", n=2))
    return [f"{name}:", *(line[:400] for line in lines[2:])]


def compare(name, options, calltrace, root):
    runtime = Path(options.freehand) / "src" / "freehand" / "runtime"
    server, results, wrong = Server(), {}, []
    start = time.monotonic()
    try:
        for side, command in (("python", [sys.executable, "-B", "src/agent.py"]),
                              ("rattlehand", [str(Path(options.program).resolve())])):
            base = root / re.sub(r"\W+", "_", name)
            shutil.rmtree(base, ignore_errors=True)
            one = Side(side, command, base, server, runtime)
            CASES[name](one)
            results[side], bad = one.results(calltrace)
            wrong += [f"{side}: {text}" for text in bad]
            if one.apart and side == "rattlehand":
                failed = [text for name, text in one.seen.items() if not text.startswith("exit 0")]
                return failed, len(server.requests), time.monotonic() - start
            if options.keep:
                kept = Path(options.keep) / side / base.name
                shutil.rmtree(kept, ignore_errors=True)
                shutil.move(base, kept)
    finally:
        server.close()
    names = list(dict.fromkeys([*results["python"], *results["rattlehand"]]))
    for one in names:
        wrong += differences(one, results["python"].get(one), results["rattlehand"].get(one))
    return wrong, len(server.requests), time.monotonic() - start


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("program")
    parser.add_argument("freehand")
    parser.add_argument("-k", default="", help="only the cases with this in their name")
    parser.add_argument("-j", type=int, default=8, help="cases at once")
    parser.add_argument("--lines", type=int, default=40, help="how much of a case's differences to show")
    parser.add_argument("--keep", help="keep both sides' folders here")
    options = parser.parse_args()
    where = Path(options.freehand) / "src" / "freehand" / "runtime" / "calltrace.py"
    spec = importlib.util.spec_from_file_location("calltrace", where)
    calltrace = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(calltrace)
    root = Path(f"/tmp/oracle-{os.getpid()}")
    chosen = [name for name in CASES if options.k in name]

    def one(name):
        try:
            return compare(name, options, calltrace, root)
        except Exception as error:  # noqa: BLE001
            return [f"the case failed: {type(error).__name__}: {error}"], 0, 0

    differ = requests = 0
    with ThreadPoolExecutor(options.j) as pool:
        for name, (wrong, count, seconds) in zip(chosen, pool.map(one, chosen)):
            requests += count
            if wrong:
                differ += 1
                more = len(wrong) - options.lines
                print(f"DIFFERS {name} ({seconds:.1f}s)", *wrong[:options.lines], sep="\n    ")
                if more > 0:
                    print(f"    ... {more} more lines")
    shutil.rmtree(root, ignore_errors=True)
    print(f"{len(chosen)} cases, {requests} requests: {differ} differ")
    return 1 if differ or not chosen else 0


if __name__ == "__main__":
    sys.exit(main())
