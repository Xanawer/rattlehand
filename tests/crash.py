#!/usr/bin/env python3
"""Kills Rattlehand at random moments, starts it again until the task is done, and checks what is left.

    python3 tests/crash.py PROGRAM FREEHAND [SESSIONS] [SEED]

Each session runs a few commands. However often the program was killed: it reaches the end, no command ran twice, each
tool call in the transcript has one result, every file is whole, and Freehand's reader accepts the trace.
"""
import json
import random
import re
import shutil
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import oracle

COMMANDS = 5


def answer(handler, body, k):
    """The next command, by how many the request shows, or the end."""
    if "input" in body:
        calls = sum(item.get("type") == "function_call" for item in body["input"])
        step = oracle.ok(oracle.say("done")) if calls >= COMMANDS else oracle.ok(oracle.bash(k, f"echo {k} >> ran; sleep 0.02"))
    elif "system" in body:
        calls = json.dumps(body["messages"]).count('"tool_use"')
        step = (oracle.claude(oracle.text("done")) if calls >= COMMANDS else
                oracle.claude(oracle.thinking("Hm"), oracle.use(k, f"echo {k} >> ran; sleep 0.02")))
    else:
        calls = sum(len(item.get("tool_calls") or []) for item in body["messages"])
        step = oracle.chat("done") if calls >= COMMANDS else oracle.chat(None, oracle.ask(k, f"echo {k} >> ran; sleep 0.02"))
    step(handler, body, k)


def calls_and_results(items):
    calls, results = [], []
    for item in items:
        parts = item["content"] if isinstance(item.get("content"), list) else []
        calls += [item["call_id"]] if item.get("type") == "function_call" else []
        calls += [call["id"] for call in item.get("tool_calls") or []]
        calls += [part["id"] for part in parts if part.get("type") == "tool_use"]
        results += [item["call_id"]] if item.get("type") == "function_call_output" else []
        results += [item["tool_call_id"]] if item.get("role") == "tool" else []
        results += [part["tool_use_id"] for part in parts if part.get("type") == "tool_result"]
    return calls, results


def session(number, seed, program, freehand, calltrace, root):
    rng, wrong, kills = random.Random(f"{seed}-{number}"), [], 0
    api = [{}, oracle.CLAUDE, oracle.CHAT][number % 3]
    server = oracle.Server()
    side = oracle.Side("rattlehand", [program], root / str(number), server, Path(freehand) / "src/freehand/runtime")
    try:
        side.session(*[answer] * 1000, **api)
        for attempt in range(300):
            process = side.start(TEST_KEY="k")
            if attempt < 60:
                time.sleep(rng.choice([rng.uniform(0, 0.02), rng.uniform(0, 0.1), rng.uniform(0, 0.3)]))
                process.kill()
            code = side.finish(process)
            if code == 0:
                break
            if code != -9:
                return [f"run {attempt} ended with {code}: {side.seen[f'run {side.runs}'][-600:]}"], kills
            kills += 1
        ran = (side.work / "ran").read_text().split() if (side.work / "ran").exists() else []
        if len(ran) != len(set(ran)):
            wrong.append(f"a command ran twice: {ran}")
        meta = json.loads((side.h / ".state" / "meta.json").read_text())
        if meta["status"] != "done":
            wrong.append(f"the status is {meta['status']}")
        calls, results = calls_and_results(side.items())
        if sorted(calls) != sorted(results) or len(calls) != len(set(calls)) or len(calls) < COMMANDS:
            wrong.append(f"calls {calls} have results {results}")
        for name in ("transcript.json", "config.json", ".state/transcript.last_good.json"):
            json.loads((side.h / name).read_text())
        reader = calltrace.Reader(calltrace.trace_dir(side.h))
        wrong += [f"request {n} of the trace is not whole" for n in reader.requests if not reader.check(n)]
        if len(reader.requests) != len(set(reader.requests)):
            wrong.append("the trace has a number twice")
        # A kill can cut the last line of a run short, and nothing else.
        broken = [line for line in (side.h / "log" / "journal.jsonl").read_text().splitlines() if line[-1:] != "}"]
        if len(broken) > kills:
            wrong.append(f"{len(broken)} broken lines in the journal after {kills} kills")
    finally:
        server.close()
    shutil.rmtree(side.base, ignore_errors=True)
    return wrong, kills


def main():
    program, freehand = str(Path(sys.argv[1]).resolve()), sys.argv[2]
    count, seed = int((sys.argv[3:] or ["60"])[0]), (sys.argv[4:] or ["1"])[0]
    sys.path.insert(0, str(Path(freehand) / "src/freehand/runtime"))
    import calltrace
    root = Path(f"/tmp/crash-{seed}")
    shutil.rmtree(root, ignore_errors=True)
    failed = killed = 0
    with ThreadPoolExecutor(12) as pool:
        for number, (wrong, kills) in enumerate(pool.map(
                lambda number: session(number, seed, program, freehand, calltrace, root), range(count))):
            killed += kills
            failed += bool(wrong)
            for text in wrong:
                print(f"session {number}: {re.sub(chr(10), chr(10) + '    ', text)}")
    print(f"{count} sessions, killed {killed} times: {failed} went wrong")
    return 1 if failed or killed < count else 0


if __name__ == "__main__":
    sys.exit(main())
