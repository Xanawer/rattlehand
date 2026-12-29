"""Compares the proved JSON writer with Python's `json.dumps(value, ensure_ascii=False)` on random values.

Usage: python3 -I json_parity.py PATH_OF_json_lines [CASES] [SEED]
"""
import json
import random
import subprocess
import sys

program, cases, seed = sys.argv[1], int((sys.argv[2:] or ["30000"])[0]), int((sys.argv[3:] or ["1"])[0])
rng = random.Random(seed)
CHARS = [chr(i) for i in range(0x90)] + list('"\\/\n\r\t\b\fé世😀\u2028\u2029\ufeff\x7f')


def text() -> str:
    return "".join(rng.choice(CHARS) for _ in range(rng.randrange(8)))


def value(depth: int):
    kind = rng.randrange(8 if depth else 6)
    if kind < 3:
        return [None, True, False][kind]
    if kind == 3:
        return rng.choice([0, -1, rng.randrange(-10**20, 10**20), rng.random() * 10 ** rng.randrange(-20, 20)])
    if kind < 6:
        return text()
    if kind == 6:
        return [value(depth - 1) for _ in range(rng.randrange(4))]
    return {text(): value(depth - 1) for _ in range(rng.randrange(4))}


def words(v) -> str:
    if v is None or v is True or v is False:
        return {None: "n", True: "t", False: "f"}[v]
    if isinstance(v, (int, float)):
        return "#" + json.dumps(v).encode().hex()
    if isinstance(v, str):
        return '"' + v.encode().hex()
    if isinstance(v, list):
        return " ".join([f"[{len(v)}", *map(words, v)])
    return " ".join([f"{{{len(v)}", *(f"{words(k)} {words(x)}" for k, x in v.items())])


values = [[], {}, [[]], [{}], "", [None], *CHARS] + [value(4) for _ in range(cases)]
reply = subprocess.run([program], input="".join(words(v) + "\n" for v in values).encode(), stdout=subprocess.PIPE,
                       check=True, timeout=60).stdout.decode().split("\n")[:-1]
assert len(reply) == len(values), (len(reply), len(values))
wrong = 0
for v, answer in zip(values, reply):
    want = json.dumps(v, ensure_ascii=False).encode()
    if bytes.fromhex(answer) != want:
        wrong += 1
        if wrong <= 5:
            print("differs:", want, "\n  Rattlehand", bytes.fromhex(answer))
print(f"{len(values)} values, {wrong} differ")
sys.exit(1 if wrong else 0)
