"""Compares FreehandR's files, as built by Rattle, with Freehand's own Python, and with the same files built by rustc.

  python3 -I parity.py cases SEED COUNT > cases.txt        the input for both programs
  python3 -I parity.py python cases.txt answers.txt FREEHAND_SRC

The second compares with Python's `json.dumps` and with Freehand's `convert` (FREEHAND_SRC is the `src` folder of
microsoft/FreeHand at 455669e5). To compare two programs, compare their answers to the same cases.
"""
import json
import math
import random
import struct
import sys

STYLES = [{}, {"ensure_ascii": False}, {"ensure_ascii": False, "separators": (",", ":")},
          {"ensure_ascii": False, "indent": 1}, {"indent": 1}]
API = ["openai-responses", "anthropic", "openai-chat"]
CHARS = [chr(i) for i in range(1, 0x90)] + list('"\\/\n\r\té世😀\u2028\ufeff\uffff')


def cases(seed: int, count: int) -> list[str]:
    rng = random.Random(seed)

    def text(size: int = 8) -> str:
        return "".join(rng.choice(CHARS) for _ in range(rng.randrange(size)))

    def number():
        kind = rng.randrange(6)
        if kind == 0:
            return rng.choice([0, -0.0, 1e16, 1e15, 9999999999999998.0, 1e-4, 1e-5, 9.5e-5, 5e-324, 1.7976931348623157e308,
                               2**63 - 1, -2**63, 2**64 - 1, 0.1, 1e22, 1e23, 2.0**-1022])
        if kind == 1:
            return rng.randrange(-2**63, 2**64)
        if kind == 2:                                  # where decimal ties are: few bits after the point
            return rng.randrange(2**49, 2**53) / 2 ** rng.randrange(1, 12) * rng.choice([1, -1])
        if kind == 3:
            return round(rng.uniform(-1000, 1000), rng.randrange(6))
        while True:
            value = struct.unpack("<d", rng.randbytes(8))[0]
            if math.isfinite(value):
                return value

    def value(depth: int):
        kind = rng.randrange(9 if depth else 6)
        if kind < 2:
            return rng.choice([None, True, False])
        if kind < 4:
            return number()
        if kind < 6:
            return text()
        if kind < 7:
            return [value(depth - 1) for _ in range(rng.randrange(5))]
        return {text(): value(depth - 1) for _ in range(rng.randrange(5))}

    def call_id() -> str:
        return rng.choice(["call_1", "call|1", "é", "", "a" * 70, "_", "toolu_01-x", "fc_" + "9" * rng.randrange(80)])

    def arguments() -> str:
        return rng.choice(["{}", "", '{"command": "ls"}', "[1]", "not json", json.dumps({text(): value(2)})])

    def image() -> str:
        return rng.choice(["data:image/png;base64,AAAA", "https://example.com/x.png", ""])

    def responses() -> dict:
        part = lambda kind: rng.choice([{"type": kind, "text": text()}, {"type": "input_image", "image_url": image()}, {"type": "refusal", "refusal": text()}])
        return rng.choice([
            lambda: {"type": "message", "role": "user", "content": rng.choice([text(), [part("input_text") for _ in range(rng.randrange(4))]])},
            lambda: {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text()} for _ in range(rng.randrange(3))]},
            lambda: {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": text()}]},
            lambda: {"type": "reasoning", "encrypted_content": "x"},
            lambda: {"type": "function_call", "call_id": call_id(), "name": "bash", "arguments": arguments()},
            lambda: {"type": "function_call_output", "call_id": call_id(), "output": rng.choice([text(), [part("input_text") for _ in range(rng.randrange(3))]])},
        ])()

    def anthropic() -> dict:
        block = lambda: rng.choice([{"type": "text", "text": text()}, {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}])
        return rng.choice([
            lambda: {"role": "user", "content": rng.choice([text(), [block() for _ in range(rng.randrange(4))]])},
            lambda: {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id(), "content": rng.choice([text(), [block() for _ in range(3)]])}, block()]},
            lambda: {"role": "assistant", "content": [{"type": "thinking", "thinking": "x"}, {"type": "text", "text": text()}, {"type": "tool_use", "id": call_id(), "name": "bash", "input": {text(): value(2)}}]},
            lambda: {"role": "system", "content": text()},
        ])()

    def chat() -> dict:
        return rng.choice([
            lambda: {"role": "user", "content": rng.choice([text(), [{"type": "text", "text": text()}, {"type": "image_url", "image_url": {"url": image()}}]])},
            lambda: {"role": "assistant", "content": rng.choice([text(), None]), "tool_calls": [{"id": call_id(), "type": "function", "function": {"name": "bash", "arguments": arguments()}} for _ in range(rng.randrange(3))]},
            lambda: {"role": "tool", "tool_call_id": call_id(), "content": text()},
            lambda: {"role": "system", "content": text()},
        ])()

    out = []
    for i in range(count):
        if i % 2:
            source = rng.randrange(3)
            items = [[responses, anthropic, chat][source]() for _ in range(rng.randrange(8))]
            out.append(f"convert {API[source]} {rng.choice(API + ['other'])} {json.dumps(items)}")
        else:
            out.append(f"dumps {json.dumps(value(4), ensure_ascii=rng.random() < 0.5)}")
    return out


def main() -> int:
    if sys.argv[1] == "cases":
        sys.stdout.reconfigure(encoding="utf-8")
        print("\n".join(cases(int(sys.argv[2]), int(sys.argv[3]))))
        return 0
    asked = open(sys.argv[2], encoding="utf-8", newline="\n").read().split("\n")[:-1]
    answers = open(sys.argv[3], encoding="utf-8", newline="\n").read().split("\n")[:-1]
    sys.path.insert(0, sys.argv[4])
    from freehand.runtime.providers import convert
    wrong = {"dumps": 0, "convert": 0}
    assert len(asked) == len(answers), (len(asked), len(answers))
    for case, answer in zip(asked, answers):
        command, rest = case.split(" ", 1)
        if command == "dumps":
            value = json.loads(rest)
            want = "\x1f".join(json.dumps(value, **style).replace("\n", "\x1e") for style in STYLES)
        else:
            source, target, rest = rest.split(" ", 2)
            items = convert(json.loads(rest), source, target)
            want = "none" if items is None else json.dumps(items)
        if answer != want:
            wrong[command] += 1
            if wrong[command] <= 3:
                print("differs:", case[:600], "\n  Python    ", want[:600], "\n  Rattlehand", answer[:600])
    print(f"{len(asked)} cases, differing from Python: {wrong}")
    return 1 if any(wrong.values()) else 0


if __name__ == "__main__":
    sys.exit(main())
