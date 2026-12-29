"""Breaks each function that has a contract on purpose, in copies, and checks that `cargo-rattle prove` refuses every one.

A refusal counts only if it is an open goal: a mutation that doesn't compile would show nothing.
Usage: python3 -I mutations.py [WORKERS]
"""
import concurrent.futures
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

package = pathlib.Path(__file__).resolve().parent.parent
MUTATIONS = [
    # file, function, text, its replacement
    ("sse/src/lib.rt", "trimmed", "if line[end - 1] != 13 {", "if line[end - 1] != 10 {"),
    ("sse/src/lib.rt", "field", "if line[i] != 58 {", "if line[i] != 59 {"),
    ("sse/src/lib.rt", "field", "&& line[start] == 32 {", "&& line[start] == 9 {"),
    ("sse/src/lib.rt", "pending", "Some(body) => Some(Event { name, body }),", "Some(body) => Some(Event { name: None, body }),"),
    ("sse/src/lib.rt", "end_line", "all.push(10);", "all.push(32);"),
    ("sse/src/lib.rt", "end_line", "return (new(), pending(name, body));", "return (Parser { line: Vec::new(), name: None, body: Some(Vec::new()) }, pending(name, body));"),
    ("sse/src/lib.rt", "feed", "if byte == 10 {", "if byte == 13 {"),
    ("sse/src/lib.rt", "finish", "if let Some(event) = event {\n        return Some(event);\n    }", "if let Some(_event) = event {\n        return None;\n    }"),
    ("sse/src/lib.rt", "read", "if let Some(event) = finish(parser) {\n        events.push(event);\n    }", "let _ = finish(parser);"),
    ("sse/src/lib.rt", "new", "Parser { line: Vec::new(), name: None, body: None }", "Parser { line: Vec::new(), name: None, body: Some(Vec::new()) }"),
    ("json/src/lib.rt", "null", "Json::Null\n}", "Json::Bool(false)\n}"),
    ("json/src/lib.rt", "put", "        out.push(byte);\n    }", "        out.push(byte);\n        out.push(byte);\n    }"),
    ("json/src/lib.rt", "hex", "87 + digit", "55 + digit"),
    ("json/src/lib.rt", "put_escaped", "return put(out, &[92, 110]);", "return put(out, &[92, 114]);"),
    ("json/src/lib.rt", "put_quoted", "out.push(34);\n    for", "for"),
    ("json/src/lib.rt", "write (array)", "first = false;\n                write(item, out);", "write(item, out);"),
    ("json/src/lib.rt", "write (object)", "put(out, &[58, 32]);", "put(out, &[58]);"),
    ("core_check/src/main.rt", "transcript", "out.push(10);", "out.push(13);"),
]


def attempt(number: int) -> tuple[bool, str]:
    file, function, old, new = MUTATIONS[number]
    with tempfile.TemporaryDirectory() as folder:
        copy = pathlib.Path(folder) / "p"
        shutil.copytree(package, copy, ignore=shutil.ignore_patterns("target"))
        path = copy / file
        text = path.read_text()
        if text.count(old) != 1:
            return False, f"{function}: the text to change occurs {text.count(old)} times"
        path.write_text(text.replace(old, new))
        crate = "rattlehand_" + file.split("/")[0]
        only = ["--lib"] if file.endswith("lib.rt") else ["--bin", crate]
        run = subprocess.run(["cargo-rattle", "prove", *only], cwd=copy, text=True, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, timeout=600)
        open_goal = re.search(r"error: `[^`]+` has goals that (its tactic doesn't prove|proofs/ doesn't answer)", run.stdout)
        refused = run.returncode != 0 and bool(open_goal) and f"Proved `{crate}`" not in run.stdout
        detail = open_goal.group(0)[7:] if open_goal else run.stdout[-600:]
        return refused, f"{crate} {function}: {'refused' if refused else 'NOT REFUSED'} ({detail})"


with concurrent.futures.ThreadPoolExecutor(int((sys.argv[1:] or ["4"])[0])) as pool:
    results = list(pool.map(attempt, range(len(MUTATIONS))))
for _, line in results:
    print(line)
print(f"{sum(ok for ok, _ in results)} of {len(results)} broken versions refused")
sys.exit(0 if all(ok for ok, _ in results) else 1)
