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
    (", or save a new one with `freehand login`", ""),
    # `curl` has its own words, and fewer classes, for what goes wrong on the network.
    ("RemoteDisconnected: Remote end closed connection without response", "Empty reply from server"),
    ("Remote end closed connection without response", "Empty reply from server"),
    (r"<urlopen error \[Errno 111\] Connection refused>",
     "Failed to connect to 127.0.0.1 port 1 after <n> ms: Couldn't connect to server"),
    (r"<urlopen error \[Errno -\d\] [\w ]+>", "Could not resolve host: api.openai.com"),
    (r'("error_type": ?)"(?:RemoteDisconnected|ConnectionError)"', r'\1"URLError"'),
    (r"(?:ConnectionError: )?Anthropic API connection failed: Connection error\. \(Server disconnected without sending "
     r"a response\.\)", "Empty reply from server"),
    # In the trace, an interrupt has the name of Rattlehand's own error.
    ('"error_type":"KeyboardInterrupt"', '"error_type":"Cancelled"'),
    ("already running in another Freehand process", "already running in another process"),
    # A warning of Anthropic's package.
    (r"(?m)^.*DeprecationWarning: The model .*\n.*\n.*\n", ""),
    # It has fewer providers and no sign-ins.
    (r"ValueError: (unknown provider .*), copilot", r"\1"),
    (r'"auth": "auto \| chatgpt \| .*"', '"auth": "auto | api_key | none: auto and api_key send the API key from '
     'api_key_env, or no Authorization header when there is none"'),
    # It reads the numbers of config.json before the first request, and names the one that is wrong.
    (r"(TypeError: int\(\) argument must be .*, not 'dict'|ValueError: invalid literal for int\(\) .*: 'many')",
     r"\1 (max_turns in config.json)"),
    ("max_turns= 1  reached", "max_turns=1 reached"),
    # It has no stack to print.
    (r"(?m)^Traceback \(most recent call last\):\n(?:(?!KeyboardInterrupt$).*\n)*KeyboardInterrupt$",
     "interrupted (SIGINT)"),
    (r"(?m)^Traceback \(most recent call last\):\n(?: .*\n)*", ""),
]


# ---- the model server ------------------------------------------------------------------------------------------------ #
class Server:
    """Answers request k with script[k](handler, body, k) and keeps each request as it was received. A request that
    only refreshes Claude's prompt cache gets `refresh` and does not count for the script."""

    def __init__(self):
        self.script, self.requests, self.refresh, self.refreshed = [], [], None, 0
        self.lock = threading.Lock()
        server = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                body = json.loads(raw)
                with server.lock:
                    k = len(server.requests) - server.refreshed
                    server.requests.append((self.path, dict(self.headers), raw))
                    if body.get("max_tokens") == 0:
                        server.refreshed += 1
                        step = server.refresh or refreshed(5, 0, 995)
                    else:
                        step = server.script[k] if k < len(server.script) else fail(400, "the script is exhausted")
                try:
                    step(self, body, k)
                except (BrokenPipeError, ConnectionResetError):
                    pass

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()

    def play(self, *script):
        self.script, self.requests, self.refresh, self.refreshed = list(script), [], None, 0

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


def claude(*blocks, stop=None, details=None, cut=False, usage=(100, 50, 850)):
    """An answer of the Messages API. With `cut`, the stream ends early without an error."""
    def step(handler, body, k):
        reason = stop or ("tool_use" if any(block["type"] == "tool_use" for block in blocks) else "end_turn")
        counts = dict(zip(("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"), usage))
        sent = [{"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": body["model"], "content": [],
            "stop_reason": None, "stop_sequence": None, "usage": {**counts, "output_tokens": 1}}}, {"type": "ping"}]
        for i, block in enumerate(blocks):
            kind = block["type"]
            empty, parts = {
                "text": ({"text": ""}, [{"type": "text_delta", "text": block.get("text")}]),
                "thinking": ({"thinking": "", "signature": ""},
                             [{"type": "thinking_delta", "thinking": block.get("thinking")},
                              {"type": "signature_delta", "signature": block.get("signature")}]),
                "tool_use": ({"id": block.get("id"), "name": block.get("name"), "input": {}},
                             [{"type": "input_json_delta", "partial_json": part}
                              for part in ("", *re.findall("(?s).{1,9}", json.dumps(block.get("input"))))]),
                "redacted_thinking": ({"data": block.get("data")}, []),
            }[kind]
            sent.append({"type": "content_block_start", "index": i, "content_block": {"type": kind, **empty}})
            sent += [{"type": "content_block_delta", "index": i, "delta": part} for part in parts
                     if not (cut and part["type"] == "signature_delta")]
            sent.append({"type": "content_block_stop", "index": i})
        if not cut:
            sent += [{"type": "message_delta", "usage": {"output_tokens": 40}, "delta": {
                "stop_reason": reason, "stop_sequence": None, **({"stop_details": details} if details else {})}},
                {"type": "message_stop"}]
        stream(handler, sent)
    return step


def refreshed(new, written, read):
    def step(handler, body, k):
        send(handler, 200, json.dumps({
            "id": "msg_k", "type": "message", "role": "assistant", "model": body["model"], "content": [],
            "stop_reason": "max_tokens", "stop_sequence": None,
            "usage": {"input_tokens": new, "cache_creation_input_tokens": written, "cache_read_input_tokens": read,
                      "output_tokens": 0}}).encode())
    return step


def text(words):
    return {"type": "text", "text": words}


def thinking(words, signature="sig"):
    return {"type": "thinking", "thinking": words, "signature": signature}


def use(k, command, **args):
    return {"type": "tool_use", "id": f"toolu_{k}", "name": "bash", "input": {"command": command, **args}}


def chat(content=None, *calls, whole=False, finish=None, usage=None, done=True, **more):
    """An answer of a Chat Completions service. `more` is further fields of the message, such as reasoning."""
    def step(handler, body, k):
        reason = finish or ("tool_calls" if calls else "stop")
        counts = {"prompt_tokens": 1000 + k, "completion_tokens": 30, "prompt_tokens_details": {"cached_tokens": 800},
                  "completion_tokens_details": {"reasoning_tokens": 5}, **(usage or {})}
        if whole:
            message = {"role": "assistant", "content": content, **({"tool_calls": list(calls)} if calls else {}), **more}
            return send(handler, 200, json.dumps({"model": body["model"], "usage": counts, "choices": [
                {"index": 0, "message": message, "finish_reason": reason}]}).encode())
        deltas = [{name: value} for name, value in more.items()]
        deltas += [{"role": "assistant", "content": part} for part in re.findall("(?s).{1,20}", content or "")]
        for i, one in enumerate(calls):
            words = one["function"]["arguments"]
            deltas.append({"tool_calls": [{**one, "index": i, "function": {**one["function"], "arguments": words[:5]}}]})
            deltas.append({"tool_calls": [{"index": i, "function": {"arguments": words[5:]}}]})
        chunks = [{"choices": [{"index": 0, "delta": delta}]} for delta in deltas]
        chunks += [{"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]},
                   {"choices": [], "usage": counts, "model": body["model"]}] if done else []
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream; charset=utf-8")
        handler.end_headers()
        for chunk in [*map(json.dumps, chunks), *(["[DONE]"] if done else [])]:
            handler.wfile.write(f": keep-alive\n\ndata: {chunk}\n\n".encode())
            handler.wfile.flush()
    return step


def ask(k, command, **args):
    return {"id": f"call_{k}", "type": "function",
            "function": {"name": "bash", "arguments": json.dumps({"command": command, **args})}}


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
        self.claude = False         # the session is on Anthropic's API
        self.offline = False        # the requests never reach the server
        self.apart = False          # Python itself fails here: Rattlehand only has to go on to the end

    def session(self, *script, task="Create hello.txt containing hello.\n", **config):
        self.server.play(*script)
        self.claude = config.get("provider") == "anthropic"
        for folder in (self.h, self.work, self.home):
            folder.mkdir(parents=True, exist_ok=True)
        (self.home / ".freehand").mkdir(mode=0o700, exist_ok=True)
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

        def alike(text):
            """Anthropic's package writes the fields of a block in an order of its own, and Rattlehand as they came."""
            if not self.claude:
                return text
            try:
                return json.dumps(json.loads(text), sort_keys=True, ensure_ascii=False)
            except ValueError:
                return "\n".join(line if line[:1] != "{" else json.dumps(json.loads(line), sort_keys=True,
                                                                         ensure_ascii=False)
                                 for line in text.split("\n")) if text[:1] == "{" else text

        seen = {name: mask(text) for name, text in self.seen.items()}
        for k, (path, headers, raw) in enumerate(self.server.requests):
            headers = {name.lower(): value for name, value in headers.items()}
            if "anthropic-version" in headers:
                # Python uses Anthropic's own package, which has headers, a path and a spelling of its own.
                path = path.replace("?beta=true", "")
                headers = {name: value for name, value in headers.items()
                           if name in ("x-api-key", "authorization", "content-type") or name.startswith("anthropic-")}
                raw = json.dumps(json.loads(raw), sort_keys=True).encode()
            seen[f"request {k} headers"] = mask(path + "\n" + "\n".join(
                f"{name}: {'<length>' if name == 'content-length' else value}"
                for name, value in sorted(headers.items())))
            seen[f"request {k} body"] = mask(raw.decode())
        for path in sorted(self.base.rglob("*")):
            name = str(path.relative_to(self.base))
            if (self.h / "src") in (path, *path.parents) or trace in path.parents:
                continue
            kind = f"mode {path.lstat().st_mode & 0o7777:o}\n"
            if path.is_symlink():
                kind += f"link to {os.readlink(path)}"
            elif path.is_file():
                data = path.read_bytes()
                try:
                    kind += mask(alike(data.decode()))
                except UnicodeDecodeError:
                    kind += f"{len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()}"
            else:
                kind += "folder"
            seen[mask(name)] = kind
        if reader.requests:
            whole = {h: mask(alike(json.dumps(value, ensure_ascii=False))) for h, value in reader.blobs.items()}
            sent = {hashlib.sha256(raw).hexdigest() for _, _, raw in self.server.requests}
            for n, record in reader.requests.items():
                if not reader.check(n):
                    wrong.append(f"trace request {n} does not match its hash")
                if record["sha"] not in sent and record["key"] != "messages" and not self.offline:
                    wrong.append(f"trace request {n} is not what the server received")
            text = (trace / "requests.jsonl").read_text()
            lines = [re.sub(r'"([0-9a-f]{64})"', lambda m: whole.get(m[1], '"<sha>"'), mask(alike(line)))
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


def pause(seconds, *sent, alive=False):
    """Sends these events, if any, and then nothing for this long, or only comments."""
    def step(handler, body, k):
        if sent:
            stream(handler, sent)
        for _ in range(round(seconds * 10)):
            if alive:
                handler.wfile.write(b": still here\n\n")
                handler.wfile.flush()
            time.sleep(0.1)
    return step


BEGUN = [{"type": "response.created", "response": {"id": "r", "status": "in_progress", "output": []}},
         {"type": "response.output_text.delta", "output_index": 0, "delta": "half"}]


@cases(before=((), False), during=(BEGUN, False), alive=(BEGUN, True))
def silent_service(t, sent, alive):
    t.session(ok(bash(1, "echo hi")), pause(1.5, *sent, alive=alive), ok(say("ok")), stream_idle_timeout_ms=500)
    t.run()


@cases(kill=(signal.SIGKILL,), interrupt=(signal.SIGINT,), terminate=(signal.SIGTERM,))
def stopped_during_a_reply(t, number):
    t.session(ok(bash(1, "echo hi")), pause(3, *BEGUN), ok(say("ok")))
    process = t.start()
    t.wait_for(lambda: len(t.server.requests) == 2)
    time.sleep(0.2)
    process.send_signal(number)
    t.finish(process)
    t.run()


@case
def stopped_during_a_wait_for_a_retry(t):
    t.session(ok(bash(1, "echo hi")), fail(500, {"error": {"message": "no"}}, Retry_After="30"), ok(say("ok")))
    process = t.start()
    t.wait_for(lambda: "retrying in" in (t.h / "log" / "harness.log").read_text())
    process.send_signal(signal.SIGINT)
    t.finish(process)
    t.run()


@case
def two_at_once(t):
    t.session(ok(bash(1, "touch begun; sleep 1")), ok(say("ok")))
    process = t.start()
    t.wait_for((t.work / "begun").exists)
    t.run()
    t.finish(process)


@case
def command_that_ignores_the_end(t):
    t.session(ok(bash(1, "trap '' TERM INT HUP; echo begun; sleep 30", timeout_s=1)),
              ok(bash(2, "setsid sleep 0.5 & echo parent")), ok(say("ok")))
    t.run()


@case
def trace_command(t):
    """Freehand's `trace --verify` on the session, which lies where Freehand looks for it."""
    t.h = t.home / ".freehand" / "sessions" / "20260101-000000-abcdef"
    t.session(ok(bash(1, edit("t['items'][0]['content'][0]['text'] = 'größe'"))), fail(503, "busy"),
              ok(bash(2, "echo hi")), ok(say("ok")))
    t.run()
    source = str(t.runtime.parents[1])
    for options in ([], ["--verify"], ["--request", "2"]):
        done = subprocess.run([sys.executable, "-B", "-m", "freehand", "trace", t.h.name, *options], cwd=t.work,
                              env={**os.environ, "PYTHONPATH": source, "FREEHAND_HOME": str(t.home / ".freehand")},
                              capture_output=True, text=True, timeout=30)
        t.seen[f"trace {' '.join(options)}"] = f"exit {done.returncode}\n{done.stdout}\n{done.stderr}"
        if options == ["--verify"] and not done.stdout.startswith("4 of 4 requests rebuild exactly"):
            t.seen["trace command"] = f"{t.name}: {done.stdout}"


# The same on Anthropic's Messages API and on Chat Completions.
CLAUDE = {"provider": "anthropic", "model": "claude-opus-5-5", "api_key_env": "TEST_KEY"}
CHAT = {"provider": "openai-chat", "model": "some-model"}
APIS = {"claude": CLAUDE, "chat": CHAT}


def answers(api, words=None, *commands, **more):
    """An answer in the API's form. A command is a string, or a pair with other arguments."""
    pairs = [(one, {}) if isinstance(one, str) else one for one in commands]
    start = more.pop("first", 1)
    if api == "claude":
        blocks = [thinking("Let me see.", f"sig{start}"), *([text(words)] if words else [])]
        return claude(*blocks, *[use(start + i, command, **args) for i, (command, args) in enumerate(pairs)], **more)
    return chat(words, *[ask(start + i, command, **args) for i, (command, args) in enumerate(pairs)], **more)


def both(**variants):
    """A case for each of the two APIs, and for each keyword if there are any."""
    def register(function):
        for api in APIS:
            for name, args in (variants or {"": ()}).items():
                label = f"{function.__name__}[{api}{'-' * bool(name)}{name}]"
                CASES[label] = lambda t, api=api, args=args: function(t, api, *args)
        return function
    return register


@both()
def conversation(t, api):
    t.session(answers(api, "Größe 😀", "echo one; exit 3", "echo two >&2"),
              answers(api, None, ("sleep 30", {"timeout_s": 1}), first=3),
              answers(api, "half", "echo three", first=4), answers(api, "all done"), answers(api, "more"), **APIS[api])
    t.run(TEST_KEY="k-1")
    t.run(TEST_KEY="k-1")


@both()
def turns_then_resume(t, api):
    t.session(*[answers(api, None, f"echo {k}", first=k) for k in range(1, 5)], answers(api, "done"), max_turns=2,
              **APIS[api])
    for _ in range(3):
        t.run(TEST_KEY="k-1")


@both(shorten=("t['items'][0]['content'] = 'short'",), no_call=("del t['items'][1]",),
      no_result=("t['items'] = [i for i in t['items'] if i.get('role') != 'tool' and 'tool_result' not in json.dumps(i)]",),
      empty=("t['items'] = []",), foreign=("t['items'].append({'type': 'message', 'role': 'user', 'content': "
                                          "[{'type': 'input_text', 'text': 'a note'}]})",),
      odd=("t['items'] += [{'role': 'user', 'content': []}, {'role': 'user', 'content': ''}, {'role': 'user'}, {}]",),
      system=("t['items'] += [{'role': 'system', 'content': 'be brief'}, {'role': 'user', 'content': 'and go on'}]",))
def edits(t, api, change):
    t.session(answers(api, "first", "echo one"), answers(api, None, edit(change), first=2),
              answers(api, None, "echo after", first=3), answers(api, "done"), **APIS[api])
    t.run(TEST_KEY="k-1")


def with_image(api, kind="native"):
    data = "base64.b64encode(Path('img.png').read_bytes()).decode()"
    source = f"{{'type': 'base64', 'media_type': 'image/png', 'data': {data}}}"
    block = {("claude", "native"): f"{{'type': 'image', 'source': {source}}}",
             ("chat", "native"): f"{{'type': 'image_url', 'image_url': {{'url': 'data:image/png;base64,' + {data}}}}}",
             ("claude", "path"): "{'type': 'image', 'path': 'img.png'}",
             ("chat", "path"): "{'type': 'image', 'path': 'img.png'}",
             ("claude", "foreign"): f"{{'type': 'input_image', 'image_url': 'data:image/png;base64,' + {data}}}",
             ("chat", "foreign"): f"{{'type': 'image', 'source': {source}}}"}[api, kind]
    return edit("import base64", f"t['items'].append({{'role': 'user', 'content': [{{'type': 'text', 'text': 'see'}}, {block}]}})")


@both(native=("native",), path=("path",), foreign=("foreign",))
def viewed_image(t, api, kind):
    t.session(answers(api, None, with_image(api, kind)), answers(api, None, "echo hi", first=2), answers(api, "seen"),
              answers(api, "again"), **APIS[api])
    (t.work / "img.png").write_bytes(PNG)
    t.run(TEST_KEY="k-1")
    t.run(TEST_KEY="k-1")


REJECTIONS = {"image": "messages.2.content.1.image.source.base64: The image data is invalid. Could not process image",
              "edit": "messages.2: `tool_use` ids were found without `tool_result` blocks",
              "thinking": "messages.1.content.0: Invalid `signature` in `thinking` block",
              "effort": "This model does not support the effort parameter.",
              "too_long": "prompt is too long: 210000 tokens > 200000 maximum"}


@both(**{name: (words,) for name, words in REJECTIONS.items()})
def rejected_request(t, api, words):
    error = {"message": words, "type": "invalid_request_error"}
    t.session(answers(api, None, with_image(api)), fail(400, {"type": "error", "error": error}),
              answers(api, None, "echo hi", first=2), fail(400, {"type": "error", "error": error}),
              answers(api, "recovered"), answers(api, "again"), **APIS[api])
    (t.work / "img.png").write_bytes(PNG)
    t.run(TEST_KEY="k-1")


@both(server_error=(500, "api_error"), overloaded=(529, "overloaded_error"), limited=(429, "rate_limit_error"))
def failure_then_success(t, api, status, kind):
    error = fail(status, {"type": "error", "error": {"type": kind, "message": "Try again"}}, Retry_After="0")
    t.session(answers(api, None, "echo hi"), error, answers(api, "ok"), **APIS[api])
    t.run(TEST_KEY="k-1")


@both(unauthorized=(401, "authentication_error"), forbidden=(403, "permission_error"), missing=(404, "not_found_error"),
      too_large=(413, "request_too_large"), limited=(429, "rate_limit_error"), overloaded=(529, "overloaded_error"))
def failure_that_lasts(t, api, status, kind):
    error = fail(status, {"type": "error", "error": {"type": kind, "message": "It is so"}}, Retry_After="0")
    t.session(answers(api, None, "echo hi"), *[error] * 9, request_max_retries=1, stream_max_retries=1, **APIS[api])
    t.run(TEST_KEY="k-1")


@both()
def error_inside_the_stream(t, api):
    # Python ends the run at one from Claude, since Anthropic's package gives it the status 200. Rattlehand tries again,
    # as both do when the same error comes as a status.
    t.apart = api == "claude"
    error = {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded", "code": "overloaded"}}
    t.session(answers(api, None, "echo hi"), events(error), answers(api, "ok"), **APIS[api])
    t.run(TEST_KEY="k-1")


@cases(claude=(CLAUDE, claude(thinking("Hm"), text("half an ans"), cut=True)),
       chat=(CHAT, chat("half an answer", done=False)))
def stream_that_ends_early(t, api, early):
    name = "claude" if api is CLAUDE else "chat"
    t.session(answers(name, None, "echo hi"), early, answers(name, "ok"), **api)
    t.run(TEST_KEY="k-1")


@both()
def dropped(t, api):
    t.session(answers(api, None, "echo hi"), hang_up, answers(api, "ok"), **APIS[api])
    t.run(TEST_KEY="k-1")


@both()
def killed_and_resumed(t, api):
    t.session(answers(api, None, "touch begun; sleep 2", "echo second"), answers(api, "ok"), **APIS[api])
    process = t.start(TEST_KEY="k-1")
    t.wait_for((t.work / "begun").exists)
    process.kill()
    t.finish(process)
    t.run(TEST_KEY="k-1")


@both()
def compacted(t, api):
    size = lambda n: {"usage": (n, 0, 0) if api == "claude" else {"prompt_tokens": n}}
    t.session(answers(api, None, "seq 1 4000", **size(9000)), answers(api, None, "seq 1 4000", first=2, **size(19500)),
              answers(api, "## Goal\nCount.", **size(15000)), answers(api, None, "echo more", first=3, **size(5000)),
              answers(api, "done"), context_window=30000,
              compaction={"enabled": True, "reserve_tokens": 12000, "keep_recent_tokens": 2000}, **APIS[api])
    t.run(TEST_KEY="k-1")


@both(low=({"reasoning_effort": "low", "reasoning_summary": "auto"},), none=({"reasoning_effort": "none"},),
      null=({"reasoning_effort": None},), capped=({"max_output_tokens": 5000},), quiet=({"status_line": False},),
      one_by_one=({"parallel_tool_calls": False},), updates=({"progress_updates": True},),
      whole=({"stream": False},), no_cache_key=({"prompt_cache_key": False},))
def api_settings(t, api, config):
    t.session(answers(api, None, "true"), answers(api, "ok"), **{**APIS[api], **config})
    t.run(TEST_KEY="k-1")


@cases(**{name: (name,) for name in ("claude-haiku-4-5", "claude-sonnet-5-6", "claude-fable-5-2", "claude-opus-4-5",
                                     "claude-3-5-haiku-20241022", "gw-claude-opus-5-6", "other-model")})
def claude_models(t, model):
    t.session(claude(thinking("Hm"), use(1, "true")), claude(text("ok")), **{**CLAUDE, "model": model},
              pricing_per_token=None)
    t.run(TEST_KEY="k-1")


@cases(**{name: (name,) for name in ("deepseek-reasoner", "gemini-3-pro", "mistral-large", "glm-5.2", "qwen3-max",
                                     "kimi-k2-thinking", "gpt-6-astra", "anthropic/claude-opus-5.5", "grok-5")})
def chat_models(t, model):
    t.session(chat(None, {**ask(1, "true"), "extra_content": {"google": {"thought_signature": "abc"}}},
                   reasoning_content="I think"), chat("so", ask(2, "true"), reasoning_content="and think"),
              chat("ok", reasoning_details=[{"type": "reasoning.text", "text": "x"}]), **{**CHAT, "model": model},
              pricing_per_token=None)
    t.run(TEST_KEY="k-1")


@cases(always=({"send_reasoning": True},), never=({"send_reasoning": False},),
       extra=({"request_extra": {"reasoning": {"effort": "high"}, "temperature": 0.5, "n": None}},))
def chat_settings(t, config):
    t.session(chat("hm", ask(1, "true"), reasoning_content="I think"), chat("so", ask(2, "true"), reasoning="More"),
              chat("ok"), **CHAT, **config)
    t.run()


@case
def chat_without_a_stream(t):
    t.session(chat(None, ask(1, "true"), whole=True), chat("ok", whole=True), **CHAT)
    t.run()


@case
def chat_without_stream_options(t):
    t.session(fail(400, {"error": {"message": "Unrecognized request argument supplied: stream_options"}}),
              chat(None, ask(1, "true")), chat("ok"), **CHAT)
    t.run()


@case
def chat_cut_by_the_length(t):
    t.session(chat("half", finish="length"), chat(None, ask(1, "true"), finish="length"), chat("ok"), **CHAT)
    t.run()


@case
def claude_refusal(t):
    t.session(claude(use(1, "true")), claude(text("I can't"), stop="refusal", details={
        "type": "refusal", "category": "cyber", "explanation": "Not this."}), claude(text("never")), **CLAUDE)
    t.run(TEST_KEY="k-1")


@case
def claude_cut_by_the_length(t):
    t.session(claude(text("half"), stop="max_tokens"), claude(use(1, "echo no"), stop="max_tokens"),
              claude(text("ok")), **CLAUDE)
    t.run(TEST_KEY="k-1")


@case
def claude_without_a_key(t):
    t.session(claude(text("ok")), **CLAUDE)
    t.run()


@case
def claude_odd_blocks(t):
    t.session(claude({"type": "redacted_thinking", "data": "xyz"}, text("a"), text("b"), use(1, "true")),
              claude(thinking("")), claude(), claude(text("ok")), **CLAUDE)
    t.run(TEST_KEY="k-1")


@cases(once=({"cache_keepalive_max": 1}, None), refused=({}, fail(400, {"type": "error", "error": {
           "type": "invalid_request_error", "message": "max_tokens: 0 is not allowed"}})),
       missed=({}, refreshed(0, 1000, 0)), off=({"cache_keepalive_s": 0}, None), too_dear=({"max_cost_usd": 0.005}, None))
def claude_cache_refresh(t, config, answer):
    t.session(claude(use(1, "sleep 1; echo ready")), claude(text("done")),
              **{**CLAUDE, "cache_keepalive_s": 0.4, "pricing_per_token": {**PRICING, "cache_write": 1.25e-5}, **config})
    t.server.refresh = answer
    t.run(TEST_KEY="k-1")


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
