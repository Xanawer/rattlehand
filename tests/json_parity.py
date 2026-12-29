"""Compares the JSON crate with Python's `json`: what each reads, writes, and says about a text that isn't JSON.

Usage: python3 -I json_parity.py PATH_OF_json_lines [CASES] [SEED]
"""
import json
import random
import subprocess
import sys

program, cases, seed = sys.argv[1], int((sys.argv[2:] or ["60000"])[0]), int((sys.argv[3:] or ["1"])[0])
rng = random.Random(seed)
CHARS = [chr(i) for i in range(0x90)] + list('"\\/\n\r\t\b\fé世😀\u2028\u2029\ufeff\x7f\ufffd')
STYLES = [dict(), dict(ensure_ascii=False), dict(ensure_ascii=False, separators=(",", ":")), dict(indent=1),
          dict(indent=1, ensure_ascii=False)]
# Bytes that mean something to a reader, so that a broken text is broken in an interesting way.
PIECES = list('{}[]:,"\\ \n\t0123456789.eE+-') + ["\\u", "\\ud83d", "\\ude00", "null", "true", "NaN", "Infinity",
                                                "-Infinity", "é", "\x01", "\x0b", "\u00a0", "/", "\\/", "x"]
FIXED = ["", " ", "[", "[1,]", "[1 2]", "{", '{"a"', '{"a":', '{"a":1,}', '{"a" 1}', "{1:2}", '"ab', '"a\\', '"a\\q"',
         '"a\\u12"', '"a\\u12', '"\\ud83d\\u12G4"', '"\\ud83d\\', '"a\nb"', "tru", "[tru]", "-", "-I", "-Infinity",
         "NaN", "01", "1.", "[1.]", "[1.e5]", "1e", "1e+", "-0", "-0.0", "1E5", "1e400", "1 x", "\ufeff1", "é x",
         '{"a":1,"b":2,"a":3}', "1" * 4300, "1" * 4301, "-" + "1" * 4301, "1.0e-7", "1e22", "5e-324", '"\\ud83d"',
         '"\\ud83d\\ude00"', '"\\ud83d\\ud83d\\ude00"', '"\\ude00\\ud83d"', '"\\uD83D\\uDe00\\u00E9"', "[" * 990 + "]" * 990,
         '{"a":' * 990 + "[]" + "}" * 990]


def text() -> str:
    return "".join(rng.choice(CHARS) for _ in range(rng.randrange(8)))


def number():
    return rng.choice([0, -1, rng.randrange(-10**20, 10**20), rng.random() * 10 ** rng.randrange(-30, 30),
                       float(rng.randrange(-10**6, 10**6)) / 64, rng.getrandbits(53) * 2.0 ** rng.randrange(-60, 60)])


def value(depth: int):
    kind = rng.randrange(8 if depth else 6)
    if kind < 3:
        return [None, True, False][kind]
    if kind == 3:
        return number()
    if kind < 6:
        return text()
    if kind == 6:
        return [value(depth - 1) for _ in range(rng.randrange(4))]
    return {text(): value(depth - 1) for _ in range(rng.randrange(4))}


def broken(whole: str) -> str:
    for _ in range(rng.randrange(1, 4)):
        at, cut = rng.randrange(len(whole) + 1), rng.randrange(3)
        whole = whole[:at] + (rng.choice(PIECES) if rng.randrange(3) else "") + whole[at + cut:]
    return whole


def spelled() -> str:
    kind = rng.randrange(6)
    if kind == 0:
        return "".join(rng.choice(PIECES) for _ in range(rng.randrange(1, 9)))
    if kind == 1:
        return "".join(rng.choice("0123456789.eE+-") for _ in range(rng.randrange(1, 9)))
    whole = json.dumps(value(4), **rng.choice(STYLES))
    return whole if kind == 2 else broken(whole)


def whole_pairs(text: str) -> str:
    """What the JSON crate makes of half a surrogate pair."""
    return "".join("\ufffd" if 0xD800 <= ord(c) < 0xE000 else c for c in text)


def not_text() -> bytes:
    """Text with some bytes changed or cut, so that most of it isn't UTF-8."""
    raw = bytearray(json.dumps("".join(rng.choice("aé世😀") for _ in range(rng.randrange(1, 5))), ensure_ascii=False).encode())
    for _ in range(rng.randrange(1, 3)):
        raw[rng.randrange(len(raw))] = rng.choice([0x80, 0xBF, 0xC0, 0xC2, 0xE0, 0xE2, 0xED, 0xF0, 0xF4, 0xF5, 0xFF, 0x41])
    return bytes(raw[:rng.randrange(1, len(raw) + 1)])


def wanted(text: str | bytes) -> list[str]:
    if isinstance(text, bytes):
        try:
            text = text.decode()
        except UnicodeDecodeError as exc:
            return ["e", str(exc), "-"]
    try:
        v = json.loads(text)
        out = ["v", *(whole_pairs(json.dumps(v, **style)) for style in STYLES)]
    except ValueError as exc:
        out = ["e", str(exc)]
    try:
        v, end = json.JSONDecoder().raw_decode(text) if text[:1] in ("{", "[") else (None, 0)
    except ValueError:
        end = 0
    return out + ([whole_pairs(json.dumps(v, ensure_ascii=False)), str(len(text[:end].encode()))] if end else ["-"])


def answered(line: str) -> list[str]:
    kind, *parts = line.split(" ")
    count = 5 if kind == "v" else 1
    out = [kind, *(bytes.fromhex(p).decode() for p in parts[:count])]
    rest = parts[count:]
    return out + (["-"] if rest == ["-"] else [bytes.fromhex(rest[0]).decode(), rest[1]])


def comparable(text: str | bytes, answer: list[str]) -> list[str]:
    """Python has no prefix for a text that is a lone word, number or string, and the agent never asks for one."""
    return answer if text[:1] in ("{", "[", b"{", b"[") else answer[:-1 if answer[-1] == "-" else -2]


def halves(text: str | bytes) -> bool:
    """Whether a style that escapes would show the difference in half a surrogate pair."""
    try:
        json.dumps(json.loads(text), ensure_ascii=False).encode()
        return False
    except UnicodeEncodeError:
        return True
    except ValueError:
        return False


texts = FIXED + [spelled() for _ in range(cases)] + [not_text() for _ in range(cases // 20)]
raw = [t if isinstance(t, bytes) else t.encode() for t in texts]
reply = subprocess.run([program], input="".join(t.hex() + "\n" for t in raw).encode(),
                       stdout=subprocess.PIPE, check=True, timeout=60).stdout.decode().split("\n")[:-1]
assert len(reply) == len(texts), (len(reply), len(texts))
wrong = read = 0
for t, line in zip(texts, reply):
    want, got = comparable(t, wanted(t)), comparable(t, answered(line))
    if halves(t):
        # Python escapes the half and the crate escapes U+FFFD, so only the styles that don't escape can agree.
        want, got = [w for i, w in enumerate(want) if i not in (1, 4)], [g for i, g in enumerate(got) if i not in (1, 4)]
    read += want[0] == "v"
    if want != got:
        wrong += 1
        if wrong <= 8:
            print(f"differs: {t[:200]!a}\n  Python     {str(want)[:300]!a}\n  Rattlehand {str(got)[:300]!a}")
print(f"{len(texts)} texts, {read} of them JSON, {wrong} differ")
sys.exit(1 if wrong or read < len(texts) // 4 else 0)
