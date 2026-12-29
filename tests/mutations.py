"""Breaks the proved code on purpose, in copies, and checks that `cargo-rattle prove` refuses every broken version.

A refusal counts only if a goal stays open or a proof (which no change touches) no longer holds. A change that doesn't
compile would show nothing, and neither would a proof that names a step which the change took away.
The last few break the JSON reader and its spec in the same way, so that only the theorem that a value reads back as
itself can notice. Usage: python3 -I mutations.py [WORKERS]
"""
import concurrent.futures
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

root = pathlib.Path(__file__).resolve().parent.parent
SSE, CUT, ENV, CALLS = (f"core/{name}/src/lib.rt" for name in ("sse", "truncate", "environment", "calls"))
READ, WRITE, SPEC = "json/src/read.rt", "json/src/write.rt", "json/specs/Reading.antt"
MUTATIONS = [
    # what breaks, then for each change: file, text, its replacement
    ("a data line isn't joined with a newline", (SSE, "all.push(10);", "all.push(32);")),
    ("a field's name ends at `;`", (SSE, "if line[i] != 58 {", "if line[i] != 59 {")),
    ("an event loses its name", (SSE, "Some(body) => Some(Event { name, body }),", "Some(body) => Some(Event { name: None, body }),")),
    ("the cut keeps one character too many", (CUT, "text, count - (limit - first)", "text, count - (limit - first) - 1")),
    ("the marker comes first", (CUT, "    put(&mut out, &text[..start]);\n    put(&mut out, marker);", "    put(&mut out, marker);\n    put(&mut out, &text[..start]);")),
    ("a text of just the limit is cut", (CUT, "|| count <= limit {", "|| count < limit {")),
    ("excluded variables are kept", (ENV, "!matched(exclude, capitals) && (", "(")),
    ("a set variable is there twice", (ENV, "if wanted && !has(set, name.text.as_slice()) {", "if wanted {")),
    ("TOKEN isn't secret", (ENV, "&[84, 79, 75, 69, 78]", "&[84, 79, 75, 69]")),
    ("the last call gets no result", (CALLS, "    put_added(steps, waiting)\n}", "    put_added(steps, Vec::new())\n}")),
    ("results split calls that belong together", (CALLS, "if !item.joins {", "if item.joins {")),
    ("the writer forgets a comma", (WRITE, "first = false;\n                write(item, layout, inside, out);", "write(item, layout, inside, out);")),
    ("a newline is written as \\r", (WRITE, "return put(out, &[92, 110]);", "return put(out, &[92, 114]);")),
    ("one level too deep is read", (READ, "if stack.len() >= DEPTH {", "if stack.len() > DEPTH {")),
    ("\\u adds up its digits wrongly", (READ, "unit % 4096 * 16", "unit % 4096 * 10")),
    ("the reader never ends at a zero byte",
     (READ, "        at += 1;\n    }\n    finish(state, at)", "        if text[at] != 0 {\n            at += 1;\n        }\n    }\n    finish(state, at)")),
    ("the reader may panic", (READ, "    if done >= wanted.len() {\n        return fault(stack, What::NoValue, begun);\n    }\n", "")),
    ("reader and spec: \\b is a tab", (READ, "98 => 8,", "98 => 9,"), (SPEC, "(eqb byte 98) (Some 8)", "(eqb byte 98) (Some 9)")),
    ("reader and spec: a number loses its first byte",
     (READ, "text.push(byte);\n        if byte == 45 {", "if byte == 45 {"),
     (SPEC, """    cond (eqb byte 45) (state stack (Digits (byte ∷ []) Sign at))
    (cond (eqb byte 48) (state stack (Digits (byte ∷ []) Zero at)) (state stack (Digits (byte ∷ []) Whole at)))""",
      """    cond (eqb byte 45) (state stack (Digits [] Sign at))
    (cond (eqb byte 48) (state stack (Digits [] Zero at)) (state stack (Digits [] Whole at)))""")),
    ("reader and spec: true and false are swapped",
     (READ, "1 => place(stack, Value::Bool(true)),\n        2 => place(stack, Value::Bool(false)),",
      "1 => place(stack, Value::Bool(false)),\n        2 => place(stack, Value::Bool(true)),"),
     (SPEC, "(cond (eqb word 1) (place stack (Boolean true))\n    (cond (eqb word 2) (place stack (Boolean false))",
      "(cond (eqb word 1) (place stack (Boolean false))\n    (cond (eqb word 2) (place stack (Boolean true))")),
]
OPEN = re.compile(r"error: `[^`]+` has goals that (?:its tactic doesn't prove|proofs/ doesn't answer)"
                  r"|error: (?![^\n]* has no field )[^\n]*\n +--> (?:\w+/)?proofs/[^\n]*")


def attempt(mutation: tuple) -> tuple[bool, str]:
    what, *changes = mutation
    with tempfile.TemporaryDirectory() as folder:
        copy = pathlib.Path(folder)
        for package in ("core", "json"):
            shutil.copytree(root / package, copy / package, ignore=shutil.ignore_patterns("target"))
        for file, old, new in changes:
            text = (copy / file).read_text()
            if text.count(old) != 1:
                return False, f"NOT TRIED  {what}: the text to change occurs {text.count(old)} times in {file}"
            (copy / file).write_text(text.replace(old, new))
        package, *inside = changes[0][0].split("/")
        manifest = copy / package / "Rattle.json"
        listed = json.loads(manifest.read_text())
        crate = inside[0] if package == "core" else "."
        listed["crates"] = {name: it for name, it in listed["crates"].items() if it["path"] == crate}
        manifest.write_text(json.dumps(listed))
        run = subprocess.run(["cargo-rattle", "prove"], cwd=copy / package, text=True, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, timeout=600)
        goal = OPEN.search(run.stdout)
        refused = run.returncode != 0 and bool(goal) and "      Proved `" not in run.stdout
        found = re.sub(r"\s+", " ", goal.group(0))[7:150] if goal else run.stdout[-900:]
        return refused, f"{'refused' if refused else 'NOT REFUSED'}  {what} ({found})"


with concurrent.futures.ThreadPoolExecutor(int((sys.argv[1:] or ["3"])[0])) as pool:
    results = list(pool.map(attempt, MUTATIONS))
for _, line in results:
    print(line)
print(f"{sum(ok for ok, _ in results)} of {len(results)} broken versions refused")
sys.exit(0 if all(ok for ok, _ in results) else 1)
