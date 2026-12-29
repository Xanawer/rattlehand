"""Compares the proved parser with Freehand's own `iter_sse` on random and awkward streams, split at random places.

Usage: python3 -I sse_parity.py PATH_OF_sse_lines [CASES] [SEED]
"""
import importlib.util
import io
import pathlib
import random
import subprocess
import sys

here = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("oracle", here.parent / "oracle" / "iter_sse.py")
oracle = importlib.util.module_from_spec(spec)
spec.loader.exec_module(oracle)

program, cases, seed = sys.argv[1], int((sys.argv[2:] or ["60000"])[0]), int((sys.argv[3:] or ["1"])[0])
rng = random.Random(seed)
PIECES = [b"event:", b"event: ", b"event", b"data:", b"data: ", b"data", b"data:  ", b"dat", b"id: 7", b":", b": ping",
          b" ", b"\r", b"\n", b"\r\n", b"\n\n", b"\r\n\r\n", b"\r\r\n", b"a", b"{\"x\": 1}", b"\xc3\xa9", b"\xc3",
          b"\xa9", b"\xf0\x9f\x98\x80", b"\xf0\x9f", b"\xff", b"\x00", b"\xe2\x80\xa8", b"\x85", b"Data: x", b"data :x",
          b"retry: 5", b"\xef\xbb\xbf"]
BY_HAND = [b"", b"\n", b"\r", b"data: x", b"data: x\n", b"data: x\n\n", b"event: e\n\ndata: y\n\n", b"data\n\n", b"data: a\ndata: b\r\n\r\n",
           b"data: x\n\r", b"data: x\r\r\r\n\r\n", b"event: a\nevent: b\ndata:\n\n", b":data: x\n\n", b"data: x\n\n\n\ndata: z"]


def stream() -> bytes:
    if rng.random() < 0.1:
        return bytes(rng.randrange(256) for _ in range(rng.randrange(40)))
    return b"".join(rng.choice(PIECES) for _ in range(rng.randrange(16)))


def split(data: bytes) -> list[bytes]:
    cuts = sorted(rng.randrange(len(data) + 1) for _ in range(rng.randrange(8)))
    return [data[a:b] for a, b in zip([0, *cuts], [*cuts, len(data)])]


streams = BY_HAND + [stream() for _ in range(cases)]
sent = "".join(",".join(chunk.hex() for chunk in split(data)) + "\n" for data in streams)
reply = subprocess.run([program], input=sent.encode(), stdout=subprocess.PIPE, check=True, timeout=60).stdout.decode()
answers = reply.split("\n")[:-1]
assert len(answers) == len(streams), (len(answers), len(streams))
events = wrong = 0
for data, answer in zip(streams, answers):
    want = list(oracle.iter_sse(io.BytesIO(data)))      # a file gives lines as http.client's response does
    got = []
    for item in answer.split():
        name, body = item.split(":")
        got.append((None if name == "-" else bytes.fromhex(name).decode("utf-8", "replace"),
                    bytes.fromhex(body).decode("utf-8", "replace")))
    events += len(want)
    if got != want:
        wrong += 1
        if wrong <= 5:
            print("differs:", data, "\n  Freehand  ", want, "\n  Rattlehand", got)
print(f"{len(streams)} streams, {events} events, {wrong} differ")
sys.exit(1 if wrong or not events else 0)
