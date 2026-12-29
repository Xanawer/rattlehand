"""A pytest plugin that lets Freehand's own tests run Rattlehand instead of Python's agent.

    RATTLEHAND=target/release/rattlehand PYTHONPATH=FREEHAND/tests:FREEHAND/src:tests \\
        python3 -m pytest -p rattlehand_plugin FREEHAND/tests/test_runtime.py

Most of these tests lay out a session, run the agent to its end and look at the files and at what the model's server
received. Those get the program. One that uses anything else of Python's agent, such as a method or a patch, is skipped,
with what it needs as the reason. Nothing here stands in for Freehand's behaviour.
"""
import os
import subprocess
import sys

import fakes
import pytest

PROGRAM = os.path.abspath(os.environ["RATTLEHAND"])
STARTED = set()             # the tests that ran the program
RESULTS = {}


def pytest_runtest_logreport(report):
    if report.when == "call" or report.outcome != "passed":
        RESULTS[report.nodeid] = report.outcome


def pytest_terminal_summary(terminalreporter):
    outcomes = [RESULTS.get(name) for name in STARTED]
    terminalreporter.write_line(f"{len(outcomes)} of these tests ran Rattlehand: {outcomes.count('passed')} passed, "
                                f"{outcomes.count('failed')} failed, {outcomes.count('skipped')} skipped later")


def run(h, **options):
    STARTED.add(os.environ["PYTEST_CURRENT_TEST"].rsplit(" ", 1)[0])
    home = os.environ.get("FREEHAND_HOME", str(h.parent / "home"))
    env = {**os.environ, "FREEHAND_SESSION": str(h), "RATTLEHAND_HOME": home}
    (h / "log").mkdir(exist_ok=True)
    with open(h / "log" / "stderr.log", "ab") as errors:
        return subprocess.run([PROGRAM], cwd=h, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=errors, text=True, **options)


class Agent:
    def __init__(self, h=None):
        object.__setattr__(self, "h", h or fakes.Path(os.environ["FREEHAND_SESSION"]))

    def run(self):
        done = run(self.h, timeout=60)
        sys.stderr.write((self.h / "log" / "stderr.log").read_text()[-3000:])
        return done.returncode

    def __getattr__(self, name):
        pytest.skip(f"uses Agent.{name}")

    def __setattr__(self, name, value):
        pytest.skip(f"sets Agent.{name}")


class Runtime:
    Agent = Agent

    def __getattr__(self, name):
        pytest.skip(f"uses agent.{name}")


def load_runtime(session):
    os.environ["FREEHAND_SESSION"] = str(session)
    return Runtime()


fakes.load_runtime = load_runtime
fakes.run_runner = lambda h, timeout=60: run(h, timeout=timeout)
