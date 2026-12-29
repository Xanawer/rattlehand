"""Compares requests, conversions between APIs and single functions with Freehand's. From FreehandR, and extended.

Usage: python3 provider_parity.py PATH_OF_rattlehand_cases FREEHAND_CHECKOUT [CASES] [SEED]

No account, provider or session is opened.
"""
from __future__ import annotations

import itertools
import base64
import copy
import io
import json
import random
import re
import struct
import subprocess
import sys
import tempfile
import urllib.parse
import zlib
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

PROGRAM = sys.argv[1]
sys.path.insert(0, str(Path(sys.argv[2]).resolve() / "src"))
CASES, SEED = int((sys.argv[3:] or ["4000"])[0]), int((sys.argv[4:] or ["1"])[0])

from freehand.runtime import agent, compaction, imagefiles, providers as p, shellenv  # noqa: E402

# Include a call and its result, mixed content, a system note and an interrupted item. Only synthetic data.
ITEMS = [
    {"role": "user", "content": [{"type": "input_text", "text": "list 测试"},
                                 {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo="}]},
    {"type": "reasoning", "id": "interrupted", "summary": []},
    {"type": "function_call", "id": "old", "name": "bash", "call_id": "call|long/nonstandard.id",
     "arguments": '{"command":"ls"}'},
    {"type": "function_call_output", "call_id": "call|long/nonstandard.id", "output": "example"},
    {"role": "user", "content": "continue"},
    {"type": "message", "id": "reply", "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]},
]
TOOLS = [{"type": "function", "name": "bash", "description": "run",
          "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}]
HOSTS = {
    "api.openai.com": ["gpt-5", "gpt-6.1-sol", "gpt-7-astra", "o3"],
    "openrouter.ai": ["anthropic/claude-opus-5-5", "google/gemini-4-neon", "minimax/minimax-m4"],
    "api.deepseek.com": ["deepseek-v3.2", "deepseek-v4-pro", "deepseek-flash", "deepseek-v5-pro"],
    "api.mistral.ai": ["mistral-large-4", "deepseek-v4-pro", "mistral-medium-26"],
    "api.moonshot.ai": ["kimi-k2.5", "kimi-k2.7", "kimi-k3", "kimi-k4"],
    "api.z.ai": ["glm-4.7", "glm-5.2", "glm-5.3", "glm-6"],
    "dashscope.aliyuncs.com": ["qwen3.8", "qwen4", "qwen5-max"],
    "generativelanguage.googleapis.com": ["gemini-4-neon"],
    "gateway.invalid": ["model", "glm-6", "kimi-k4", "MiniMax-M4", "deepseek-v4", "claude-opus-6"],
}
for domain in ("api.minimax.io", "api.minimax.cn", "api.minimaxi.com"):
    HOSTS[domain] = ["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3", "MiniMax-M2.5"]
EFFORT = [None, "none", "off", "low", "medium", "high", "xhigh", "max", "persistent"]
TIMED = [{"type": "reasoning_deadline", "deadline": "x"}, {"type": "clock_call", "id": "c"}]


def case(op, model, items, host="gateway.invalid", **options):
    cfg = dict(model=model, api_base=f"https://{host}/v1", stream=True, parallel_tool_calls=True, **options)
    return SimpleNamespace(op=op, cfg=cfg, items=items, prompt="Offline comparison.", tools=TOOLS, h="/nonexistent",
                           meta={"session_id": "00000000000040008000000000000001"})


def cases():
    formats = (p.RESPONSES, p.CHAT, p.ANTHROPIC)
    transcripts = {dst: p.convert(ITEMS, p.RESPONSES, dst) for dst in formats}
    for src, dst in itertools.product(formats, repeat=2):
        a = case("convert", "", transcripts[src])
        a.src, a.dst = src, dst
        yield a, p.convert(a.items, src, dst)
    for plan, effort, stream, compacting in itertools.product([False, True], EFFORT, [False, True], [False, True]):
        a = case("responses", "gpt-6.1-sol", ITEMS + TIMED, reasoning_effort=effort, reasoning_summary="auto",
                 max_output_tokens=1024, service_tier="default")
        a.cfg.update(stream=stream, parallel_tool_calls=not stream)
        a.plan, a._compacting = plan, compacting
        yield a, p.Responses().body(a, plan)
    for name, effort in itertools.product(["claude-3-5-sonnet", "claude-opus-5-5", "claude-opus-6"], EFFORT):
        items = transcripts[p.ANTHROPIC] + [{"role": "system", "content": "note"}]
        a = case("anthropic", name, items, reasoning_effort=effort, reasoning_summary="auto")
        a.cfg.update(parallel_tool_calls=False)
        yield a, p.Anthropic().params(a)
    for host, models in HOSTS.items():
        for name, effort, style in itertools.product(models, EFFORT, ["auto", "on", "off"]):
            items = transcripts[p.CHAT] + [{"role": "assistant", "content": None, "reasoning_content": "partial"}]
            a = case("chat", name, items, host, reasoning_effort=effort, send_reasoning=style, max_output_tokens=99)
            a._no_stream_options = style == "off"
            if style == "on":
                a.cfg["request_extra"] = {"temperature": 0.1, "reasoning_effort": "low"}
            yield a, p.Chat().body(a)


def edited_transcripts(workdir):
    """Requests after an edit mixes provider-specific text, tool results and attachments."""
    data = "iVBORw0KGgo="
    url = "data:image/png;base64," + data
    native = {"type": "image_url", "image_url": {"url": url, "detail": "high"}}
    sources = [
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}},
        {"type": "image", "source": {"type": "url", "url": "https://example.invalid/a.png"}},
        {"type": "image", "source": {}},
    ]
    attachments = [
        native,
        {"type": "image_url", "image_url": url, "detail": "low"},
        {"type": "image_url", "image_url": {"image_url": native}},
        {"type": "input_image", "image_url": url, "detail": "auto"},
        *sources,
        {"type": "image_url", "image_url": {"url": ""}},
        {"type": "image_url", "image_url": {"image_url": []}},
        {"type": "image_url"},
    ]
    for image, (host, model) in itertools.product(attachments, [
        ("api.deepseek.com", "deepseek-v4-pro"), ("openrouter.ai", "anthropic/claude-opus-5-5"),
        ("api.mistral.ai", "mistral-large-4"), ("gateway.invalid", "example"),
    ]):
        items = [
            {"role": "assistant", "content": None, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": [
                {"type": "output_text", "text": "第一行"}, {"type": "text", "text": "\nsecond line"}, image]},
            {"role": "user", "content": [
                {"type": "input_text", "text": "check the attachment"},
                {**image, "cache_control": {"type": "ephemeral"}},
            ]},
        ]
        a = case("chat", model, items, host)
        yield a, p.Chat().body(a)

    # Look at file signatures, including paths in tool results. The tests only read this disposable folder.
    images = [*sources, {"type": "image", "path": "missing.png"}, {"type": "image", "path": "a\0b"}]
    for i, header in enumerate([b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff\xe0", b"GIF89a", b"RIFF....WEBP", b"text"]):
        path = workdir / f"attachment {i}.txt"
        path.write_bytes(header + b"synthetic data")
        images.append({"type": "image", "path": path.name})
        images.append({"type": "image", "path": str(path)})
    for image, nested in itertools.product(images, (False, True)):
        parts = [{"type": "text", "text": "see image"}, {**image, "cache_control": {"type": "ephemeral"}}]
        items = [{"role": "user", "content": parts}]
        if nested:
            items = [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "bash", "input": {}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": parts}]},
            ]
        a = case("anthropic", "claude-opus-5-5", items, workdir=str(workdir))
        yield a, p.Anthropic().params(a)


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


PNG = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 3, 8, 0, 0, 0, 0)) + chunk(
    b"IDAT", zlib.compress(b"\0\0\0" * 3)) + chunk(b"IEND", b"")
IMAGES = {
    "whole.png": PNG,
    "whole.jpg": b"\xff\xd8\xff\xc0\0\x11\x08\0\x05\0\x07" + b"\0" * 10 + b"\xff\xda" + b"\0" * 9 + b"\xff\xd9",
    "whole.gif": b"GIF89a\x04\0\x05\0\0\0\0" + b"\x2c" + b"\1" * 12 + b"\0;",
    "whole.webp": b"RIFF" + struct.pack("<I", 20) + b"WEBPVP8 " + b"\0" * 12,
}


def whole_images(root):
    """Images that are sent, kept in a session's folder, and looked for where they may not be."""
    workdir, home, outside = root / "work", root / "session", root / "outside"
    for folder in (workdir, home / "images", outside):
        folder.mkdir(parents=True)
    names = []
    for name, data in IMAGES.items():
        for folder in (workdir, home / "images", outside):
            (folder / name).write_bytes(data)
            (folder / f"cut {name}").write_bytes(data[:-3])
            names += [str(folder / name), str(folder / f"cut {name}"), (folder / name).as_uri()]
        names += [name, f"cut {name}", f"../outside/{name}", f"x/../{name}", f"file://localhost{workdir}/{name}"]
    (workdir / "link.png").symlink_to(outside / "whole.png")
    (workdir / "pixel%20.png").write_bytes(PNG)
    names += ["link.png", str(workdir), "", "~/none.png", "https://example.invalid/a.png", "data:image/png;base64,AAAA",
              f"file://other{workdir}/whole.png", f"file://{workdir}/pixel%2520.png", "file:relative.png", "a\0b"]
    for name, provider, pending in itertools.product(names, (p.RESPONSES, p.CHAT, p.ANTHROPIC), (False, True)):
        blocks = [{"type": "image", "path": name}, {"type": "input_image", "image_url": name, "detail": "low"},
                  {"type": "image_url", "image_url": {"url": name, "detail": "high"}, "cache_control": {"a": 1}},
                  {"type": "image", "source": {"type": "url", "url": name}},
                  {"type": "tool_result", "tool_use_id": "t", "content": [{"type": "image", "path": name}]}, "text"]
        items = [{"role": "user", "content": blocks}, {"role": "assistant", "content": blocks}, {"role": "user"}]
        cfg = {"workdir": str(workdir)}
        fake = SimpleNamespace(cfg=cfg, h=home, items=items, provider=SimpleNamespace(name=provider))
        # `capture` takes one message, or the whole transcript.
        kept = [*imagefiles.capture(fake, items[0]), *items[1:]] if pending else imagefiles.capture(fake)
        yield SimpleNamespace(op="capture", items=items[:1] if pending else items, pending=pending, provider=provider,
                              cfg=cfg, h=str(home)), kept[:1] if pending else kept
        fake.items = kept
        yield SimpleNamespace(op="outgoing", items=kept, provider=provider, h=str(home)), imagefiles.outgoing(
            fake, provider)
        if provider == p.ANTHROPIC and not pending:
            a = case("anthropic", "claude-opus-5-5", items, workdir=str(workdir))
            yield a, p.Anthropic().params(a)
    before = [{"role": "user", "content": "look"}]
    for data, label in itertools.product([*IMAGES.values(), PNG[:30], b"no image"], ["", "short", "l" * 401]):
        url = "data:image/png;base64," + base64.b64encode(data).decode()
        parts = [{"type": "input_text", "text": label}, {"type": "input_image", "image_url": url}]
        for after in (before + [{"role": "user", "content": parts}], [{"role": "user", "content": parts}]):
            yield SimpleNamespace(op="viewed", before=before, after=after), agent.viewed_images(before, after)
            for tokens in (0, 7, 1000, 99999):
                yield (SimpleNamespace(op="estimate", tokens=tokens, before=before, after=after),
                       agent.estimate_tokens(tokens, before, after))


# Every pattern that Rattlehand's shell uses, as Freehand's source has it. `(?i)` stands for re.I, and `(?s)` for re.S.
PATTERNS = [
    r"(?is)<title>(.*?)</title>", r"<[^>]+>", r"\s+", r"^[a-zA-Z0-9_-]{1,64}$", r"https?://\S+$",
    r"(?i)`tool_use` ids were found without `tool_result` blocks|No tool output found for function call",
    r"(?i)\b(?:messages|input)(?:\[\d+\]|\.\d+)(?:\.content)?(?:\s|:|$)",
    r"(?i)\b(?:missing field|invalid type|unknown variant|unknown field)\b",
    r"(?i)input_image image_url normalization error|\binvalid_image(?:_[a-z]+)?\b",
    r"(?i)\beffort\b|\breasoning_effort\b", r"(?i)persistent|clock|reasoning_deadline",
    r"(?i)\b(?:image|vision|multimodal)\b", r"(?i)reasoning|encrypted|thinking|signature|thought",
    r"^(?:deepseek-(?:reasoner|r\d|v[4-9])|kimi-k[2-9]|glm-)", r"^glm-(?:5\.[3-9]|[6-9])",
    r"^claude-(?:opus|sonnet|haiku|fable)-(?:[6-9]|\d{2,})", r"(?i)rate limit|too many requests|throttl",
    r"(?i)^(?:deepseek-(?:reasoner|r\d|v3\.2|v[4-9]|flash)|kimi-k[2-9]|glm-(?:4\.[5-9]|[5-9])|minimax-m[2-9]|"
    r"qwen[3-9]|qwq)",
    r"(?i)context[_ ](?:length|window).*(?:exceed|limit)|exceeds.*context (?:window|length)|maximum context|"
    r"prompt (?:is )?too long|input token count.*exceeds|maximum prompt length",
    # Not Freehand's, but they reach what those don't.
    r"(a|ab)(c|bcd)*?d?", r"^(?:a*)*b", r"(?:a?){3}b{2,3}", r"x*", r"[\]a-]+|\.", r"\w+\b\W*", r"(?s)a.b$", r"a.b$",
]
WORDS = ["<title>", "</title>", "<", ">", " ", "\n", "\t", "\u00a0", "messages", "input", "[1]", "[12]", ".3",
         ".content", ":", "missing field", "unknown variant", "effort", "reasoning_", "image", "vision", "invalid_image",
         "_url", "deepseek-", "v4", "v3.2", "r1", "kimi-k3", "glm-5.3", "glm-", "claude-", "opus-", "6", "12", "a", "ab",
         "abcd", "b", "bb", "c", "d", "x", "xx", "]", "-", ".", "_", "context", "length", "window", "exceeds", "maximum",
         "limit", "prompt ", "is ", "too long", "rate ", "https://", "a/b?c", "é", "世", "ſ", "K", "İ", "ı", "\x1c"]


def functions(rng):
    for _ in range(CASES):
        pattern = rng.choice(PATTERNS)
        text = "".join(rng.choice([str, str.upper, str.title])(rng.choice(WORDS)) for _ in range(rng.randrange(9)))
        found = re.search(pattern, text)
        groups = [found[0], *(g or "" for g in found.groups())] if found else None
        yield SimpleNamespace(op="match", pattern=pattern, text=text), groups
        replaced = re.sub(pattern, "_", text)
        yield SimpleNamespace(op="replace", pattern=pattern, text=text, **{"with": "_"}), replaced
        yield SimpleNamespace(op="splitlines", text=text.replace("a", rng.choice("\r\x0b\x1d\x85\u2028"))), None
        number = rng.choice([rng.random() * 10 ** rng.randrange(-6, 9), rng.randrange(-4000, 4000) / 16])
        places = rng.randrange(7)
        yield SimpleNamespace(op="round", number=number, places=places), float(round(number, places))
        status, code = rng.choice([400, 413, 429, 200]), rng.choice([None, "context_length_exceeded", "x"])
        yield (SimpleNamespace(op="overflow", status=status, code=code, text=text),
               compaction.overflow(SimpleNamespace(status=status, code=code, body=text)))
    for text in ["3", "-2", " 1.5 ", "1e3", "nan", "inf", "soon", "", "Wed, 21 Oct 2015 07:28:00 GMT",
                 "Sun, 06 Nov 1994 08:49:37 +0200", "29 Feb 2000 23:59:59 GMT", "Wed, 21 Foo 2015 07:28:00 GMT"]:
        yield SimpleNamespace(op="retry_after", text=text), p._retry_after({"Retry-After": text})
    for text in ["https://API.example.com/v1", "http://u:p@h:80/x", "http://[::1]:4000/v1", "http://127.0.0.1:1", "x",
                 "", "https://h?q", "https://h#f/x"]:
        host = urllib.parse.urlsplit(text).hostname or ""
        yield SimpleNamespace(op="host", text=text), host or (None if "://" not in text else "")
    for name in [*agent.PRICING, "gw-gpt-6-astra", "deepseek/deepseek-reasoner", "my-gateway-claude-opus-5-5", "GPT-6-SOL",
                 "gw/gpt-6-astra@team-a", "unknown-Model", "", "x:free", "a/b-kimi-k3:free"]:
        yield SimpleNamespace(op="price", model=name), [agent.base_model(name), agent.PRICING.get(name)]
    for provider in (p.RESPONSES, p.CHAT, p.ANTHROPIC):
        items = [*p.convert(ITEMS, p.RESPONSES, provider), {"role": "tool", "tool_call_id": "x", "content": "long " * 900}, {"role": "user", "content": "end"}]
        yield (SimpleNamespace(op="serialize", items=items, provider=provider),
               compaction.serialize(items, SimpleNamespace(name=provider)))


IDS = ["a", "b", "call_1", "é", None, 7]


def transcript(rng, provider):
    """Calls and results in any order, with some lost, repeated or without an ID, as an edited transcript may be."""
    def some():
        return [rng.choice(IDS) for _ in range(rng.randrange(3))]
    items = []
    for _ in range(rng.randrange(9)):
        kind = rng.randrange(4)
        if provider == p.RESPONSES:
            name = rng.choice(["function_call", "function_call", "function_call_output", "reasoning", "message"])
            items.append({"type": name, "call_id": rng.choice(IDS)} if rng.random() < .9 else {"type": name})
        elif provider == p.CHAT:
            calls = [{"id": i, "function": {"name": "bash"}} for i in some()]
            items.append([{"role": "assistant", "tool_calls": calls}, {"role": "assistant", "content": "x"},
                          {"role": "tool", "tool_call_id": rng.choice(IDS), "content": "y"},
                          {"role": "user", "content": "z", "tool_calls": calls}][kind])
        else:
            calls = [{"type": "tool_use", "id": i} for i in some()] + ["text", {"type": "text", "text": "x"}]
            results = [{"type": "tool_result", "tool_use_id": i} for i in some()]
            items.append([{"role": "assistant", "content": calls}, {"role": "assistant", "content": "x"},
                          {"role": "user", "content": results}, {"role": "user", "content": calls}][kind])
    return items


def core(rng):
    """The functions that are proved, with what the shell adds to them."""
    def text(pieces, most):
        return "".join(rng.choice(pieces) for _ in range(rng.randrange(most)))
    def patterns():
        return [text([*"**?[]!-aAbBcCzÉß_", "KEY", "[!", "[a-c]", "a-"], 8) for _ in range(rng.randrange(3))]
    for _ in range(CASES):
        letters = text(["a", "é", "世", "🙂", "\n", "long "], 30)
        limit = rng.randrange(-2, 30)
        yield (SimpleNamespace(op="truncate", text=letters, limit=limit), agent.truncate_middle(letters, limit, "/out.txt"))
        env = {text([*"aAbBcCzéßſ-[]!_*?", "KEY", "secret", "Token", "HOME", "PATH"], 6): str(i) for i in range(6)}
        policy = {"inherit": rng.choice(["all", "ALL", "core", "None", None, "", 3]),
                  "ignore_default_excludes": rng.choice([True, False, None, 0]),
                  "exclude": rng.choice([patterns(), patterns(), None, "ab", {"*b": 1}, ["a", 1]]),
                  "include_only": rng.choice([patterns(), None, []]),
                  "set": rng.choice([None, {}, {rng.choice([*env, "NEW"]): rng.choice(
                      ["x", "", None, True, 1, 1.5, 1e22, [1, "a'b", None], {"k": [False]}])}])}
        policy = {k: v for k, v in policy.items() if rng.random() < .6}
        yield SimpleNamespace(op="filter", env=env, policy=policy), shellenv.filter_env(env, policy)
        # One pattern with brackets, against every name that is near it.
        letters = "[]!-ABC*?\\^"
        inside = "".join(rng.choice(letters) for _ in range(rng.randrange(6)))
        pattern = rng.choice(["[", "[!", "A[", "*["]) + inside + rng.choice(["]", "]", "]*", "]B", ""])
        env = {a + b: "" for a in letters + "D" for b in ["", *letters]}
        policy = {rng.choice(["exclude", "include_only"]): [pattern]}
        yield SimpleNamespace(op="filter", env=env, policy=policy), shellenv.filter_env(env, policy)
        provider = rng.choice([p.RESPONSES, p.CHAT, p.ANTHROPIC])
        items = transcript(rng, provider)
        after = copy.deepcopy(items)
        added = p.get(provider).pair_calls(after, "lost")
        yield SimpleNamespace(op="pair", items=items, provider=provider), [added, after]
        stream = text(["data:", "data", "event:", "event: x", " ", ":", "\n", "\n", "\n\n", "\r\n", "\r", "é", "id: 3", "x"], 25)
        ends = sorted(rng.randrange(len(stream) + 1) for _ in range(rng.randrange(4)))
        chunks = [stream[a:b] for a, b in zip([0, *ends], [*ends, len(stream)])]
        yield (SimpleNamespace(op="events", chunks=chunks),
               [list(event) for event in p.iter_sse(io.BytesIO(stream.encode()))])


def compare(root):
    (root / "edited").mkdir()
    rows = [*cases(), *edited_transcripts(root / "edited"), *whole_images(root), *functions(random.Random(SEED)),
            *core(random.Random(SEED))]
    for row, _ in rows:
        row.h = str(getattr(row, "h", ""))
    result = subprocess.run([PROGRAM], input="".join(json.dumps(vars(row)) + "\n" for row, _ in rows), text=True,
                            stdout=subprocess.PIPE, check=True)
    totals, different = Counter(), Counter()
    for (row, wanted), got in zip(rows, result.stdout.split("\n")[:-1], strict=True):
        totals[row.op] += 1
        if row.op == "splitlines":
            wanted = row.text.splitlines()
        # Numbers as Python compares them, but a float is no whole number.
        if json.dumps(json.loads(got), sort_keys=True) != json.dumps(wanted, sort_keys=True):
            different[row.op] += 1
            if different[row.op] <= 5:
                print("DIFFERENT", json.dumps(vars(row))[:1500], "\n  Freehand  ", json.dumps(wanted)[:1500],
                      "\n  Rattlehand", got[:1500])
    print("compared", sum(totals.values()), "cases:", dict(totals))
    print("different:", dict(different) or "none")
    return int(bool(different))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/var/tmp") as directory:
        raise SystemExit(compare(Path(directory).resolve()))
