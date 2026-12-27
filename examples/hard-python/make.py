"""Writes crates/palinex-core/assets/hard-python-tests.json, the "Hard Python tests" task set.

Run: python examples/hard-python/make.py
It first checks that every reference solution passes its tests, and that every
wrong solution ("mutant") fails them.
"""
import json
import pathlib
import subprocess
import sys
import tempfile

TAIL = """

Use only the Python standard library. Return only the complete Python source code for `solution.py` in a fenced ```python block."""

TASKS = []


def task(title, category, prompt, reference, tests, mutants):
    TASKS.append(
        dict(
            title=title,
            category=category,
            prompt=prompt.strip() + TAIL,
            reference=reference.strip() + "\n",
            tests=tests.strip() + "\n\n\nif __name__ == \"__main__\":\n    unittest.main()\n",
            mutants=mutants,
        )
    )


# ---------------------------------------------------------------- cron
CRON = '''
from datetime import datetime, timedelta


def _parse(field, low, high):
    values = set()
    for part in field.split(","):
        body, _, step = part.partition("/")
        step = int(step) if step else 1
        if body == "*":
            first, last = low, high
        elif "-" in body:
            first, last = map(int, body.split("-"))
        else:
            first = last = int(body)
        values.update(range(first, last + 1, step))
    return values


def next_run(expr, after):
    minute, hour, dom, month, dow = expr.split()
    minutes = sorted(_parse(minute, 0, 59))
    hours = sorted(_parse(hour, 0, 23))
    doms = _parse(dom, 1, 31)
    months = _parse(month, 1, 12)
    dows = {d % 7 for d in _parse(dow, 0, 7)}
    start = after.replace(second=0, microsecond=0) + timedelta(minutes=1)
    day = start.replace(hour=0, minute=0)
    for _ in range(3660):
        in_dom = day.day in doms
        in_dow = (day.weekday() + 1) % 7 in dows
        if dom != "*" and dow != "*":
            match = in_dom or in_dow
        else:
            match = in_dom and in_dow
        if match and day.month in months:
            for h in hours:
                for m in minutes:
                    moment = day.replace(hour=h, minute=m)
                    if moment >= start:
                        return moment
        day += timedelta(days=1)
    return None
'''
task(
    "Find the next run of a cron schedule",
    "scheduling",
    """
Implement `next_run(expr, after)`.

- `expr` has five fields separated by single spaces: minute (0-59), hour (0-23), day of month (1-31), month (1-12), day of week (0-7, where 0 and 7 are both Sunday).
- A field is a comma-separated list. Each item is `*`, a number `n`, or a range `a-b` with `a <= b`. `*` and `a-b` can be followed by a step `/s`: it takes every `s`-th value, counted from the first value of the range (or from the lowest value of the field for `*`).
- `after` is a naive `datetime`. Return the first matching minute that is strictly later than `after`, as a `datetime` with zero seconds and microseconds.
- Day rule: if both the day-of-month field and the day-of-week field are something other than exactly `*`, a day matches when either field matches. Otherwise a day must match both fields.
- The month must always match.
- Return `None` if there is no match in the 3,650 days after `after`.
- It must be fast: less than one second, also when the next run is years away or does not exist.
""",
    CRON,
    '''
import random
import time
import unittest
from datetime import datetime, timedelta

from solution import next_run


def expand(field, low, high):
    out = set()
    for part in field.split(","):
        body, _, step = part.partition("/")
        lo, hi = (low, high) if body == "*" else (map(int, body.split("-")) if "-" in body else (int(body), int(body)))
        out |= {v for i, v in enumerate(range(lo, hi + 1)) if i % int(step or 1) == 0}
    return out


def brute(expr, after, days):
    mi, ho, dm, mo, dw = expr.split()
    M, H, D, N = expand(mi, 0, 59), expand(ho, 0, 23), expand(dm, 1, 31), expand(mo, 1, 12)
    W = {v % 7 for v in expand(dw, 0, 7)}
    t = after.replace(second=0, microsecond=0) + timedelta(minutes=1)
    for _ in range(days * 1440):
        a, b = t.day in D, t.isoweekday() % 7 in W
        day = (a or b) if dm != "*" and dw != "*" else (a and b)
        if day and t.month in N and t.hour in H and t.minute in M:
            return t
        t += timedelta(minutes=1)
    return None


class Test(unittest.TestCase):
    def test_strictly_later_and_seconds(self):
        self.assertEqual(next_run("0 12 * * *", datetime(2026, 3, 1, 12, 0)), datetime(2026, 3, 2, 12, 0))
        self.assertEqual(next_run("0 12 * * *", datetime(2026, 3, 1, 11, 59, 59, 5)), datetime(2026, 3, 1, 12, 0))

    def test_day_rule(self):
        # 2026-02-13 is a Friday.
        self.assertEqual(next_run("0 0 20 * 5", datetime(2026, 2, 13, 0, 0)), datetime(2026, 2, 20))
        self.assertEqual(next_run("0 0 15 * 5", datetime(2026, 2, 13, 0, 0)), datetime(2026, 2, 15))
        self.assertEqual(next_run("0 0 * * 7", datetime(2026, 2, 13, 0, 0)), datetime(2026, 2, 15))

    def test_step_star_counts_as_restricted(self):
        self.assertEqual(next_run("0 0 */31 * 3", datetime(2026, 2, 2, 0, 0)), datetime(2026, 2, 4))

    def test_rare_and_impossible_are_fast(self):
        start = time.perf_counter()
        self.assertEqual(next_run("59 23 29 2 *", datetime(2024, 2, 29, 23, 59)), datetime(2028, 2, 29, 23, 59))
        self.assertIsNone(next_run("0 0 31 2,4,6 *", datetime(2026, 1, 1)))
        self.assertLess(time.perf_counter() - start, 2)

    def test_against_brute_force(self):
        rng = random.Random(7)

        def field(lo, hi):
            kind = rng.randrange(5)
            a = rng.randint(lo, hi)
            b = rng.randint(a, hi)
            return ["*", str(a), f"{a}-{b}", f"*/{rng.randint(2, 9)}", f"{a}-{b}/{rng.randint(1, 4)},{rng.randint(lo, hi)}"][kind]

        for _ in range(60):
            expr = " ".join([field(0, 59), field(0, 23), field(1, 28), "*", field(0, 7)])
            after = datetime(2026, 1, 1) + timedelta(minutes=rng.randrange(525600))
            self.assertEqual(next_run(expr, after), brute(expr, after, 62), (expr, after))
''',
    [("day_rule_is_and", CRON.replace("match = in_dom or in_dow", "match = in_dom and in_dow"))],
)

# ---------------------------------------------------------------- semver
SEMVER = '''
import re

_ID = r"[0-9A-Za-z-]+(?:\\\\.[0-9A-Za-z-]+)*"
_PART = re.compile(r"^(\\\\^|~|>=|<=|>|<|=)?\\\\s*([0-9]+|[xX*])(?:\\\\.([0-9]+|[xX*]))?(?:\\\\.([0-9]+|[xX*]))?(?:-(" + _ID + r"))?(?:\\\\+" + _ID + r")?$")


def _key(version):
    core, pre = version
    if not pre:
        return core, (1,)
    ids = tuple((0, int(p), "") if p.isdigit() else (1, 0, p) for p in pre.split("."))
    return core, (0, ids)


def _read(text):
    op, *nums, pre = _PART.match(text).groups()
    parts = []
    for n in nums:
        if n is None or n in "xX*":
            break
        parts.append(int(n))
    return op or "", parts, pre if len(parts) == 3 else None


def _full(parts, pre=None):
    return tuple(parts + [0] * (3 - len(parts))), pre


def _bump(parts, index):
    return tuple([*parts[:index], parts[index] + 1] + [0] * (2 - index)), None


def _comparators(text):
    text = text.strip()
    hyphen = re.match(r"^(\\\\S+)\\\\s+-\\\\s+(\\\\S+)$", text)
    if hyphen:
        _, low, low_pre = _read(hyphen.group(1))
        _, high, high_pre = _read(hyphen.group(2))
        out = [(">=", _full(low, low_pre))]
        if len(high) == 3:
            out.append(("<=", _full(high, high_pre)))
        elif high:
            out.append(("<", _bump(high, len(high) - 1)))
        return out
    out = []
    for item in re.sub(r"(\\\\^|~|>=|<=|>|<|=)\\\\s+", r"\\\\1", text).split():
        op, parts, pre = _read(item)
        n = len(parts)
        if n == 0:
            out.append(("<", _full([0])) if op in ("<", ">") else (">=", _full([0])))
        elif op == "^":
            index = next((i for i, v in enumerate(parts) if v), n - 1)
            out += [(">=", _full(parts, pre)), ("<", _bump(parts, index))]
        elif op == "~":
            out += [(">=", _full(parts, pre)), ("<", _bump(parts, min(1, n - 1)))]
        elif n == 3:
            out.append((op or "=", _full(parts, pre)))
        elif op == ">":
            out.append((">=", _bump(parts, n - 1)))
        elif op == "<=":
            out.append(("<", _bump(parts, n - 1)))
        elif op in (">=", "<"):
            out.append((op, _full(parts)))
        else:
            out += [(">=", _full(parts)), ("<", _bump(parts, n - 1))]
    return out or [(">=", _full([0]))]


def satisfies(version, range_):
    _, parts, pre = _read(version)
    v = _full(parts, pre)
    tests = {
        "=": lambda a, b: a == b,
        ">": lambda a, b: a > b,
        ">=": lambda a, b: a >= b,
        "<": lambda a, b: a < b,
        "<=": lambda a, b: a <= b,
    }
    for option in range_.split("||"):
        comps = _comparators(option)
        if not all(tests[op](_key(v), _key(c)) for op, c in comps):
            continue
        if pre and not any(c[1] and c[0] == v[0] for _, c in comps):
            continue
        return True
    return False
'''.replace("\\\\", "\\")
task(
    "Resolve npm version ranges",
    "parsing",
    """
Implement `satisfies(version, range_)`, which returns `True` if a version is inside an npm-style range.

- A version is `MAJOR.MINOR.PATCH`, optionally followed by a pre-release `-id.id...` and build metadata `+...`. Build metadata is ignored everywhere.
- Order: compare the three numbers first. With equal numbers, a version with a pre-release is lower than the one without. Pre-releases are compared identifier by identifier: two numeric identifiers numerically, two others in ASCII order, a numeric identifier is lower than a non-numeric one, and if all shared identifiers are equal the shorter list is lower.
- A range is one or more comparator sets separated by `||`. It matches if any set matches. A set is comparators separated by spaces, and all must match. There may be spaces between an operator and its version.
- Operators: `=` (or none), `>`, `>=`, `<`, `<=`.
- A version in a comparator may be partial (`1`, `1.2`) or use `x`, `X` or `*` for the missing parts. `1.2` and `1.2.x` mean `>=1.2.0 <1.3.0`, `1` means `>=1.0.0 <2.0.0`, and `*` or an empty set matches `>=0.0.0`. With operators: `>1.2` means `>=1.3.0`, `<=1.2` means `<1.3.0`, `>=1.2` means `>=1.2.0`, `<1.2` means `<1.2.0`.
- `~1.2.3` means `>=1.2.3 <1.3.0`, `~1.2` means `>=1.2.0 <1.3.0`, `~1` means `>=1.0.0 <2.0.0`.
- `^` allows changes that do not modify the leftmost non-zero number: `^1.2.3` means `>=1.2.3 <2.0.0`, `^0.2.3` means `>=0.2.3 <0.3.0`, `^0.0.3` means `>=0.0.3 <0.0.4`. If all given numbers are zero, the last given number is the one that must not change: `^0.0` means `>=0.0.0 <0.1.0`, `^0` means `>=0.0.0 <1.0.0`. `^1.2` means `>=1.2.0 <2.0.0`.
- Hyphen set `A - B` (with spaces around the hyphen) means `>=A <=B`. A partial A is filled with zeros. A partial B includes everything that starts with it: `1.2.3 - 2.3` means `>=1.2.3 <2.4.0`.
- Pre-release rule: a version with a pre-release matches a set only if, in addition, at least one comparator written in that set has a pre-release itself and has the same MAJOR.MINOR.PATCH as the version.

All input is valid.
""",
    SEMVER,
    '''
import unittest

from solution import satisfies

YES = """
1.2.3|1.2.3
1.2.3+b7|=1.2.3
1.9.9|^1.2.3
0.2.9|^0.2.3
0.0.3|^0.0.3
0.0.9|^0.0
0.9.0|^0
0.9.9|^0.x
1.9.0|^1.2
1.2.9|~1.2.3
1.9.9|~1
1.2.0|~1.2
1.2.7|1.2.x
1.7.0|1
4.5.6|*
4.5.6|
4.5.6|x
1.3.0|>1.2
1.2.9|<=1.2
1.2.0|>=1.2
1.1.9|<1.2
1.2.3|1.2.3 - 2.3.4
2.3.9|1.2.3 - 2.3
1.2.0|1.2 - 2
2.9.9|1.2 - 2
1.5.0|>= 1.2.3 < 2
3.0.1|^1.0.0 || ^3.0.0
1.2.3-beta.4|^1.2.3-beta.2
1.2.3|^1.2.3-beta.2
1.2.3-beta.10|>1.2.3-beta.9
1.2.3-alpha.beta|>1.2.3-alpha.1
1.2.3-alpha.1|>1.2.3-alpha
1.0.0-rc.1|>=1.0.0-rc.1 <2.0.0
1.2.3-beta|1.2.3-alpha - 1.2.3
0.0.1-beta|~0.0.1-beta
""".strip("\\n").split("\\n")
NO = """
1.2.4|1.2.3
2.0.0|^1.2.3
0.3.0|^0.2.3
0.0.4|^0.0.3
0.1.0|^0.0
1.0.0|^0
1.3.0|~1.2.3
2.0.0|~1
1.2.9|>1.2
1.3.0|<=1.2
1.2.0|<1.2
2.4.0|1.2.3 - 2.3
3.0.0|1.2 - 2
2.0.0|^1.0.0 || ^3.0.0
1.2.4-beta.2|^1.2.3-beta.2
2.0.0-rc.1|^1.2.3
3.4.5-alpha.9|>1.2.3-alpha.3
1.2.3-beta|*
1.2.3-beta|1.2.3
1.2.3-beta.2|>1.2.3-beta.10
1.2.3-1|>1.2.3-alpha
1.2.3-alpha|>=1.2.3-alpha.0
2.0.0-beta|>=1.0.0-beta || <1.0.0-beta
""".strip("\\n").split("\\n")


class Test(unittest.TestCase):
    def test_matches(self):
        for line in YES:
            version, range_ = line.split("|", 1)
            self.assertIs(satisfies(version, range_), True, line)

    def test_does_not_match(self):
        for line in NO:
            version, range_ = line.split("|", 1)
            self.assertIs(satisfies(version, range_), False, line)
''',
    [("no_prerelease_rule", SEMVER.replace("if pre and not any", "if False and not any"))],
)

# ---------------------------------------------------------------- regex
REGEX = '''
def _parse(p):
    pos = 0

    def alternation():
        nonlocal pos
        options = [sequence()]
        while pos < len(p) and p[pos] == "|":
            pos += 1
            options.append(sequence())
        return ("alt", options)

    def sequence():
        nonlocal pos
        items = []
        while pos < len(p) and p[pos] not in "|)":
            item = atom()
            if pos < len(p) and p[pos] in "*+?":
                item = (p[pos], item)
                pos += 1
            items.append(item)
        return ("seq", items)

    def atom():
        nonlocal pos
        c = p[pos]
        pos += 1
        if c == "(":
            inner = alternation()
            pos += 1
            return inner
        if c == ".":
            return ("set", True, [])
        if c == "\\\\":
            pos += 1
            return ("set", False, [(p[pos - 1], p[pos - 1])])
        if c != "[":
            return ("set", False, [(c, c)])
        negate = p[pos] == "^"
        pos += negate
        ranges = []
        while p[pos] != "]":
            low = member()
            if p[pos] == "-" and p[pos + 1] != "]":
                pos += 1
                ranges.append((low, member()))
            else:
                ranges.append((low, low))
        pos += 1
        return ("set", negate, ranges)

    def member():
        nonlocal pos
        if p[pos] == "\\\\":
            pos += 1
        pos += 1
        return p[pos - 1]

    return alternation()


def full_match(pattern, text):
    def ends(node, starts):
        kind = node[0]
        if kind == "set":
            _, negate, ranges = node
            return {i + 1 for i in starts if i < len(text) and any(a <= text[i] <= b for a, b in ranges) != negate}
        if kind == "seq":
            for item in node[1]:
                starts = ends(item, starts)
            return starts
        if kind == "alt":
            return set().union(*(ends(option, starts) for option in node[1]))
        if kind == "?":
            return starts | ends(node[1], starts)
        seen = ends(node[1], starts) if kind == "+" else set(starts)
        new = seen
        while new:
            new = ends(node[1], new) - seen
            seen = seen | new
        return seen

    return len(text) in ends(_parse(pattern), {0})
'''.replace("\\\\\\\\", "\\\\")
task(
    "Write a regular expression matcher",
    "algorithms",
    """
Implement `full_match(pattern, text)`, which returns `True` if the pattern matches the whole text.

- Supported: literal characters, `.` (any one character, including a newline), `*`, `+`, `?`, alternation `|`, groups `( )` that can be nested and quantified, and character classes such as `[a-z0-9_]` and `[^abc]`.
- A backslash makes the next character a literal, inside and outside a class. There are no special escapes, so `\\\\d` matches the letter `d`.
- Inside a class, every character except `]`, `\\\\`, a leading `^`, and a `-` between two characters is a literal. A `-` at the start or the end of a class is a literal.
- An empty alternative or an empty group matches the empty string: `a|` and `()` are valid.
- The pattern is always valid, and one item never has two quantifiers in a row.
- Do not import `re`, `regex`, `fnmatch` or `sre_*`, and do not use `eval`, `exec` or `__import__`.
- It must not become exponentially slow. For example, `(a*)*b`, `(a|a)*b` and `(a|aa)+b` against 2,000 letters `a` must each finish within a few seconds.
""".replace("\\\\\\\\", "\\\\").replace("\\\\", "\\"),
    REGEX,
    '''
import pathlib
import random
import re
import time
import unittest

import solution
from solution import full_match


class Test(unittest.TestCase):
    def test_is_own_work(self):
        source = pathlib.Path(solution.__file__).read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"^\\s*(import|from)\\s+(re|regex|fnmatch|sre_\\w+)\\b|__import__|\\beval\\(|\\bexec\\(|importlib", source, re.M))

    def test_fixed_cases(self):
        cases = [
            ("", "", True), ("a|", "", True), ("()", "", True), ("()*a", "a", True),
            (".", "\\n", True), ("a.c", "abc", True), ("a.c", "ac", False),
            ("(ab|a)(bc|c)", "abc", True), ("(a|b)*abb", "ababb", True), ("a?b+c*", "bbb", True),
            ("[a-c]+", "abcabd", False), ("[^a-c]+", "xyz", True), ("[-a]+", "a-a", True), ("[a-]+", "-a", True),
            ("[a^]+", "^a", True), ("[.]", "x", False), ("[*+?|()]+", "(*|?)", True),
            ("\\\\.", ".", True), ("\\\\.", "x", False), ("\\\\d", "d", True), ("\\\\d", "5", False),
            ("[\\\\]x]+", "]x", True), ("[\\\\\\\\]", "\\\\", True), ("((a?)+)+b", "aab", True), ("(a*)+", "", True),
        ]
        for pattern, text, expected in cases:
            self.assertIs(bool(full_match(pattern, text)), expected, (pattern, text))

    def test_not_exponential(self):
        for pattern in ["(a*)*b", "(a|a)*b", "(a|aa)+b", "((a?)*)*b"]:
            start = time.perf_counter()
            self.assertFalse(full_match(pattern, "a" * 400))
            self.assertLess(time.perf_counter() - start, 3, pattern)

    def test_against_python(self):
        rng = random.Random(11)

        def make(depth):
            pick = rng.randrange(7 if depth else 4)
            if pick < 2:
                return rng.choice("abc")
            if pick == 2:
                return "."
            if pick == 3:
                return rng.choice(["[ab]", "[^a]", "[a-c]", "[b-]"])
            if pick == 4:
                return make(depth - 1) + make(depth - 1)
            if pick == 5:
                return "(" + make(depth - 1) + "|" + make(depth - 1) + ")"
            return "(" + make(depth - 1) + ")" + rng.choice("*+?")

        for _ in range(1500):
            pattern = make(4)
            text = "".join(rng.choice("abc-") for _ in range(rng.randrange(7)))
            self.assertEqual(bool(full_match(pattern, text)), re.fullmatch(pattern, text, re.S) is not None, (pattern, text))
'''.replace("\\\\\\\\\\\\\\\\", "\\\\\\\\"),
    [("star_needs_one", REGEX.replace('if kind == "+" else set(starts)', 'if kind in "+*" else set(starts)'))],
)

# ---------------------------------------------------------------- json
JSON = '''
class JSONError(ValueError):
    def __init__(self, pos):
        super().__init__("invalid JSON at " + str(pos))
        self.pos = pos


_ESCAPES = {'"': '"', "\\\\": "\\\\", "/": "/", "b": "\\b", "f": "\\f", "n": "\\n", "r": "\\r", "t": "\\t"}


def parse(text):
    n = len(text)
    i = 0

    def skip():
        nonlocal i
        while i < n and text[i] in " \\t\\n\\r":
            i += 1

    def hex4():
        nonlocal i
        value = 0
        for _ in range(4):
            if i >= n or text[i] not in "0123456789abcdefABCDEF":
                raise JSONError(i)
            value = value * 16 + int(text[i], 16)
            i += 1
        return value

    def string():
        nonlocal i
        i += 1
        out = []
        while True:
            if i >= n or text[i] < " ":
                raise JSONError(i)
            c = text[i]
            i += 1
            if c == '"':
                break
            if c != "\\\\":
                out.append(c)
                continue
            if i >= n or (text[i] not in _ESCAPES and text[i] != "u"):
                raise JSONError(i)
            c = text[i]
            i += 1
            if c != "u":
                out.append(_ESCAPES[c])
                continue
            code = hex4()
            if 0xDC00 <= code < 0xE000 and out and len(out[-1]) == 2:
                high = int(out[-1][1:], 10) if False else out[-1][1]
                out[-1] = chr(0x10000 + ((ord(high) - 0xD800) << 10) + (code - 0xDC00))
            elif 0xD800 <= code < 0xDC00:
                out.append("\\0" + chr(code))
            else:
                out.append(chr(code))
        return "".join(part[1] if len(part) == 2 else part for part in out)

    def number():
        nonlocal i
        start = i
        real = False

        def digits():
            nonlocal i
            if i >= n or text[i] not in "0123456789":
                raise JSONError(i)
            while i < n and text[i] in "0123456789":
                i += 1

        if text[i] == "-":
            i += 1
        if i < n and text[i] == "0":
            i += 1
        else:
            digits()
        if i < n and text[i] == ".":
            real = True
            i += 1
            digits()
        if i < n and text[i] in "eE":
            real = True
            i += 1
            if i < n and text[i] in "+-":
                i += 1
            digits()
        return float(text[start:i]) if real else int(text[start:i])

    def word(name, value):
        nonlocal i
        for c in name:
            if i >= n or text[i] != c:
                raise JSONError(i)
            i += 1
        return value

    def key():
        nonlocal i
        if i >= n or text[i] != '"':
            raise JSONError(i)
        name = string()
        skip()
        if i >= n or text[i] != ":":
            raise JSONError(i)
        i += 1
        return name

    stack = []
    while True:
        skip()
        if i >= n:
            raise JSONError(i)
        c = text[i]
        if c == "[":
            i += 1
            skip()
            if i < n and text[i] == "]":
                i += 1
                value = []
            else:
                stack.append(([], None))
                continue
        elif c == "{":
            i += 1
            skip()
            if i < n and text[i] == "}":
                i += 1
                value = {}
            else:
                stack.append(({}, key()))
                continue
        elif c == '"':
            value = string()
        elif c == "t":
            value = word("true", True)
        elif c == "f":
            value = word("false", False)
        elif c == "n":
            value = word("null", None)
        elif c == "-" or c in "0123456789":
            value = number()
        else:
            raise JSONError(i)
        while True:
            skip()
            if not stack:
                if i < n:
                    raise JSONError(i)
                return value
            box, name = stack.pop()
            if name is None:
                box.append(value)
                close = "]"
            else:
                box[name] = value
                close = "}"
            if i < n and text[i] == ",":
                i += 1
                if close == "}":
                    skip()
                    stack.append((box, key()))
                else:
                    stack.append((box, None))
                break
            if i < n and text[i] == close:
                i += 1
                value = box
                continue
            raise JSONError(i)
'''.replace("int(out[-1][1:], 10) if False else ", "")
task(
    "Write a strict JSON parser",
    "parsing",
    """
Implement `parse(text)`.

- It accepts exactly the JSON of RFC 8259 and returns Python values: `dict`, `list`, `str`, `int` for numbers without a fraction or exponent, `float` for other numbers, `True`, `False`, `None`. With a repeated key, the last value wins.
- For anything else it raises `ValueError`. That includes `NaN`, `Infinity`, trailing commas, leading zeros, text after the value, raw control characters in strings, and whitespace other than space, tab, newline and carriage return.
- In strings, all JSON escapes work. An escaped surrogate pair such as `\\ud83d\\ude00` becomes one character.
- Nesting of 100,000 levels, such as `[[[...]]]`, must work without a recursion error.
- Do not import `json`, `ast` or any other parser, and do not use `eval` or `exec`.
""",
    JSON,
    '''
import json
import pathlib
import random
import re
import unittest

import solution
from solution import parse


def same(a, b):
    return type(a) is type(b) and (
        a.keys() == b.keys() and all(same(a[k], b[k]) for k in a) if isinstance(a, dict)
        else len(a) == len(b) and all(map(same, a, b)) if isinstance(a, list)
        else a == b
    )


def refuse(name):
    raise ValueError(name)


class Test(unittest.TestCase):
    def test_is_own_work(self):
        source = pathlib.Path(solution.__file__).read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"^\\s*(import|from)\\s+(json|ast|yaml|plistlib)\\b|__import__|\\beval\\(|\\bexec\\(|importlib", source, re.M))

    def test_values(self):
        for text in ['0', '-0', '-0.0', '1e3', '1E+2', '12.50', '[]', '{}', ' [ 1 , "a" ] ', '{"a":1,"a":[2]}', 'true', 'null',
                     '"\\\\u0041\\\\n\\\\/"', '"\\\\ud83d\\\\ude00"', '"é"']:
            self.assertTrue(same(parse(text), json.loads(text)), text)

    def test_errors(self):
        bad = [
            "", "  ", "[1,]", "01", "-", "1.", ".5", "+1",
            "1e", "1 2", "trux", "tru", '{"a" 1}', '{"a":1,}', "{1:2}", '"ab',
            '"a\\\\x"', '"u\\\\u12g4"', '"a\\nb"', "[1 2]", "[", "]", "NaN", "-Infinity",
            "[1}", "\\u00a01", "1\\u0660", "'a'", "[1]]", "0x10", "1_000", '"\\\\u 123"',
        ]
        for text in bad:
            with self.assertRaises(ValueError, msg=repr(text)):
                parse(text)

    def test_deep_nesting(self):
        depth = 100_000
        value = parse("[" * depth + "]" * depth)
        count = 1
        while value:
            value = value[0]
            count += 1
        self.assertEqual(count, depth)
        value = parse('{"a":' * 20_000 + "1" + "}" * 20_000)
        while isinstance(value, dict):
            value = value["a"]
        self.assertEqual(value, 1)

    def test_against_python(self):
        rng = random.Random(5)
        seeds = ['{"a":[1,-2.5e3,"x\\\\u00e9\\\\n"],"b":{"c":null,"d":[true,false]}}', '[{"k":"v"},[],{},"",0,1.0]']
        for _ in range(3000):
            text = list(rng.choice(seeds))
            for _ in range(rng.randrange(3)):
                at = rng.randrange(len(text))
                text[at:at + rng.randrange(2)] = rng.choice(list('{}[],:"\\\\0e.-tn x'))
            text = "".join(text)
            try:
                expected = json.loads(text, parse_constant=refuse)
            except ValueError:
                with self.assertRaises(ValueError, msg=text):
                    parse(text)
            else:
                self.assertTrue(same(parse(text), expected), text)
''',
    [("trailing_junk", JSON.replace("                if i < n:\n                    raise JSONError(i)\n                return value", "                return value"))],
)

# ---------------------------------------------------------------- spreadsheet
SHEET = '''
import re

_TOKEN = re.compile(r"\\\\s*(?:(\\\\d+(?:\\\\.\\\\d+)?)|([A-Z]+\\\\d+)|(SUM|MIN|MAX|AVG)|(.))")


class _Error(Exception):
    pass


def _column(name):
    value = 0
    for c in name:
        value = value * 26 + ord(c) - 64
    return value


def _letters(value):
    out = ""
    while value:
        value, rest = divmod(value - 1, 26)
        out = chr(65 + rest) + out
    return out


def _cells(a, b):
    (ca, ra), (cb, rb) = (re.match(r"([A-Z]+)(\\\\d+)", x).groups() for x in (a, b))
    c1, c2 = sorted((_column(ca), _column(cb)))
    r1, r2 = sorted((int(ra), int(rb)))
    return [_letters(c) + str(r) for c in range(c1, c2 + 1) for r in range(r1, r2 + 1)]


def _parse(text):
    tokens = []
    text = text.strip()
    at = 0
    while at < len(text):
        m = _TOKEN.match(text, at)
        at = m.end()
        kind = "num" if m.group(1) else "ref" if m.group(2) else "fn" if m.group(3) else "op"
        tokens.append((kind, m.group(m.lastindex)))
    tokens.append(("end", ""))
    pos = 0
    uses = []

    def take():
        nonlocal pos
        pos += 1
        return tokens[pos - 1]

    def add():
        node = mul()
        while tokens[pos][1] in ("+", "-") and tokens[pos][0] == "op":
            node = (take()[1], node, mul())
        return node

    def mul():
        node = unary()
        while tokens[pos][1] in ("*", "/") and tokens[pos][0] == "op":
            node = (take()[1], node, unary())
        return node

    def unary():
        if tokens[pos] == ("op", "-"):
            take()
            return ("neg", unary())
        node = atom()
        if tokens[pos] == ("op", "^"):
            take()
            return ("^", node, unary())
        return node

    def atom():
        kind, value = take()
        if kind == "num":
            return ("num", float(value))
        if kind == "ref":
            uses.append(value)
            return ("ref", value)
        if kind == "fn":
            take()
            args = []
            while True:
                if tokens[pos][0] == "ref" and tokens[pos + 1] == ("op", ":"):
                    a = take()[1]
                    take()
                    cells = _cells(a, take()[1])
                    uses.extend(cells)
                    args.extend(("cell", c) for c in cells)
                else:
                    args.append(add())
                if take()[1] == ")":
                    return (value, args)
        node = add()
        take()
        return node

    return add(), uses


def evaluate(cells):
    trees = {}
    for name, raw in cells.items():
        if isinstance(raw, str):
            trees[name] = _parse(raw[1:])
    state = {}
    order = []
    cyclic = set()
    for root in trees:
        if root in state:
            continue
        state[root] = 1
        stack = [(root, iter(trees[root][1]))]
        while stack:
            name, rest = stack[-1]
            for other in rest:
                if other not in trees:
                    continue
                if state.get(other) == 1:
                    cyclic.add(other)
                elif other not in state:
                    state[other] = 1
                    stack.append((other, iter(trees[other][1])))
                    break
            else:
                state[name] = 2
                order.append(name)
                stack.pop()
    users = {}
    for name, (_, uses) in trees.items():
        for other in uses:
            users.setdefault(other, []).append(name)
    queue = list(cyclic)
    bad = set(queue)
    while queue:
        for user in users.get(queue.pop(), []):
            if user not in bad:
                bad.add(user)
                queue.append(user)
    values = {n: float(v) for n, v in cells.items() if not isinstance(v, str)}
    values.update(dict.fromkeys(bad, "#CYCLE!"))

    def run(node):
        kind = node[0]
        if kind == "num":
            return node[1]
        if kind in ("ref", "cell"):
            value = values.get(node[1], 0.0)
            if isinstance(value, str):
                raise _Error
            return value
        if kind == "neg":
            return -run(node[1])
        if kind in ("SUM", "MIN", "MAX", "AVG"):
            found = [run(a) for a in node[1] if a[0] != "cell" or a[1] in cells]
            if kind == "SUM":
                return float(sum(found))
            if not found:
                if kind == "AVG":
                    raise _Error
                return 0.0
            return sum(found) / len(found) if kind == "AVG" else min(found) if kind == "MIN" else max(found)
        a, b = run(node[1]), run(node[2])
        if kind == "+":
            return a + b
        if kind == "-":
            return a - b
        if kind == "*":
            return a * b
        if kind == "/":
            if b == 0:
                raise _Error
            return a / b
        return a ** b

    for name in order:
        if name not in bad:
            try:
                values[name] = run(trees[name][0])
            except _Error:
                values[name] = "#DIV/0!"
    return {name: values[name] for name in cells}
'''.replace("\\\\", "\\")
task(
    "Build a spreadsheet engine",
    "algorithms",
    """
Implement `evaluate(cells)`.

- `cells` maps names such as `"A1"` or `"AB12"` to a number or to a formula string that starts with `=`. Return a dict with the same keys, where every value is a `float` or an error string. Do not change the input.
- A formula has non-negative numbers (`2`, `0.5`), cell names, `+ - * /` with the usual precedence, unary minus, parentheses, optional spaces, and `SUM(A1:B3)`, which adds a rectangle. `SUM` takes exactly one rectangle. Its corners can be in any order, and columns continue after `Z` with `AA`.
- A cell that is not in `cells` counts as `0`.
- Dividing by zero gives `#DIV/0!`. A cell that uses a cell with an error, directly or in a rectangle, gets that error too.
- Every cell that is part of a circular reference, and every cell that depends on one, directly or indirectly, is `#CYCLE!`. A cell in its own `SUM` rectangle is circular too.
- If both errors apply to a cell, the result is `#CYCLE!`.
- A chain of 20,000 cells that each refer to the one before must work without a recursion error and in a few seconds.

All formulas are valid.
""",
    SHEET,
    '''
import time
import unittest

from solution import evaluate


def one(formula, **cells):
    return evaluate({**cells, "ZZ99": formula})["ZZ99"]


class Test(unittest.TestCase):
    def test_arithmetic(self):
        for formula, expected in {
            "=1+2*3": 7, "=8/4/2": 1, "=7-3-2": 2, "=-(1 + 2)*3": -9, "=2*-3": -6, "= 0.5 * ( 4 - 1 )": 1.5, "=-2*-2": 4, "=2-(3-(4-5))": -2,
        }.items():
            self.assertAlmostEqual(one(formula), expected, msg=formula)

    def test_types_and_input(self):
        cells = {"A1": 2, "B1": "=A1"}
        result = evaluate(cells)
        self.assertEqual(result, {"A1": 2.0, "B1": 2.0})
        self.assertTrue(all(type(v) is float for v in result.values()))
        self.assertEqual(cells, {"A1": 2, "B1": "=A1"})

    def test_rectangles(self):
        data = {"A1": 1, "A2": 2, "B1": 10, "B3": 30}
        self.assertEqual(one("=SUM(A1:B3)", **data), 43)
        self.assertEqual(one("=SUM(B3:A1)", **data), 43)
        self.assertEqual(one("=SUM(A3:B1)", **data), 43)
        self.assertEqual(one("=SUM(Y1:AB1)+1", Z1=5, AA1=7, AC1=100), 13)
        self.assertEqual(one("=2*SUM(A1:A1)-SUM(A1:A2)", **data), -1)
        self.assertEqual(one("=C9+1"), 1)
        self.assertEqual(one("=SUM(C1:D9)"), 0)

    def test_errors(self):
        result = evaluate({"A1": "=1/0", "A2": "=A1+1", "A3": "=SUM(A1:A2)", "A4": "=1/C9", "A5": 3})
        self.assertEqual(result, {"A1": "#DIV/0!", "A2": "#DIV/0!", "A3": "#DIV/0!", "A4": "#DIV/0!", "A5": 3.0})

    def test_cycles(self):
        result = evaluate({
            "A1": "=B1", "B1": "=C1+1", "C1": "=A1", "D1": "=C1*2", "E1": "=D1+1/0", "F1": "=F1", "G1": 4, "H1": "=G1",
            "I1": "=SUM(I1:I2)", "I2": 1, "J1": "=1/0+A1",
        })
        self.assertEqual({k for k, v in result.items() if v == "#CYCLE!"}, {"A1", "B1", "C1", "D1", "E1", "F1", "I1", "J1"})
        self.assertEqual(result["H1"], 4)
        # K depends on a cycle through a cell that was visited first.
        result = evaluate({"K1": "=L1+M1", "L1": "=M1", "M1": "=L1", "N1": "=K1", "O1": 1, "P1": "=O1"})
        self.assertEqual([result[k] for k in ("K1", "L1", "M1", "N1", "P1")], ["#CYCLE!"] * 4 + [1.0])

    def test_long_chain(self):
        start = time.perf_counter()
        n = 20_000
        cells = {f"A{i}": f"=A{i - 1}+1" for i in range(n, 1, -1)}
        cells["A1"] = 1
        self.assertEqual(evaluate(cells)[f"A{n}"], n)
        self.assertLess(time.perf_counter() - start, 8)
''',
    [("cycle_does_not_spread", SHEET.replace("                queue.append(user)\n", "                pass\n"))],
)

# ---------------------------------------------------------------- range map
RANGES = '''
from bisect import bisect_left, bisect_right


class RangeMap:
    def __init__(self):
        self._starts = []
        self._rows = []

    def _cut(self, lo, hi):
        """Remove [lo, hi) and return where a row for it belongs."""
        first = bisect_right(self._starts, lo) - 1
        if first < 0 or self._rows[first][1] <= lo:
            first += 1
        last = bisect_left(self._starts, hi)
        keep = []
        if first < last:
            a, b, v = self._rows[first]
            if a < lo:
                keep.append((a, lo, v))
            a, b, v = self._rows[last - 1]
            if b > hi:
                keep.append((hi, b, v))
        self._rows[first:last] = keep
        self._starts[first:last] = [r[0] for r in keep]
        return first + (1 if keep and keep[0][0] < lo else 0)

    def set(self, lo, hi, value):
        if lo >= hi:
            return
        at = self._cut(lo, hi)
        left = right = at
        if at and self._rows[at - 1][1] == lo and self._rows[at - 1][2] == value:
            left -= 1
            lo = self._rows[left][0]
        if at < len(self._rows) and self._rows[at][0] == hi and self._rows[at][2] == value:
            hi = self._rows[at][1]
            right += 1
        self._rows[left:right] = [(lo, hi, value)]
        self._starts[left:right] = [lo]

    def delete(self, lo, hi):
        if lo < hi:
            self._cut(lo, hi)

    def get(self, key, default=None):
        at = bisect_right(self._starts, key) - 1
        if at >= 0 and key < self._rows[at][1]:
            return self._rows[at][2]
        return default

    def items(self):
        return list(self._rows)
'''
task(
    "Keep a map of ranges",
    "data structures",
    """
Implement a class `RangeMap` that maps integer ranges to string values. All ranges are half-open: `[lo, hi)` contains `lo` but not `hi`.

- `set(lo, hi, value)` gives every key in `[lo, hi)` this value and overwrites what was there.
- `delete(lo, hi)` removes every key in `[lo, hi)`.
- If `lo >= hi`, `set` and `delete` do nothing.
- `get(key, default=None)` returns the value of one key, or `default`.
- `items()` returns a list of `(lo, hi, value)` tuples, sorted by `lo`, with the fewest possible rows: neighboring ranges that touch and have the same value are one row.
- Keys can be negative and as large as 10**15, so do not store single keys.
- 60,000 mixed calls on a map with up to 20,000 rows must finish in a few seconds, so `get`, `set` and `delete` must not walk through all rows.
""",
    RANGES,
    '''
import random
import time
import unittest

from solution import RangeMap


class Test(unittest.TestCase):
    def test_basics(self):
        m = RangeMap()
        m.set(0, 10, "a")
        m.set(3, 5, "b")
        self.assertEqual(m.items(), [(0, 3, "a"), (3, 5, "b"), (5, 10, "a")])
        self.assertEqual([m.get(k) for k in (-1, 0, 3, 4, 5, 9, 10)], [None, "a", "b", "b", "a", "a", None])
        self.assertEqual(m.get(10, "z"), "z")
        m.set(3, 5, "a")
        self.assertEqual(m.items(), [(0, 10, "a")])
        m.delete(4, 4)
        m.set(7, 2, "x")
        self.assertEqual(m.items(), [(0, 10, "a")])
        m.delete(2, 4)
        m.set(2, 4, "a")
        self.assertEqual(m.items(), [(0, 10, "a")])
        m.set(-(10 ** 15), 10 ** 15, "c")
        self.assertEqual(m.items(), [(-(10 ** 15), 10 ** 15, "c")])

    def test_against_brute_force(self):
        rng = random.Random(3)
        for _ in range(150):
            m, plain = RangeMap(), {}
            for _ in range(40):
                lo, hi = rng.randint(-12, 12), rng.randint(-12, 12)
                if rng.random() < 0.3:
                    m.delete(lo, hi)
                    for k in range(lo, hi):
                        plain.pop(k, None)
                else:
                    v = rng.choice("ab")
                    m.set(lo, hi, v)
                    plain.update(dict.fromkeys(range(lo, hi), v))
                rows = []
                for k in sorted(plain):
                    if rows and rows[-1][1] == k and rows[-1][2] == plain[k]:
                        rows[-1][1] = k + 1
                    else:
                        rows.append([k, k + 1, plain[k]])
                self.assertEqual([list(r) for r in m.items()], rows)
                self.assertEqual([m.get(k) for k in range(-14, 14)], [plain.get(k) for k in range(-14, 14)])

    def test_speed(self):
        m = RangeMap()
        rng = random.Random(1)
        start = time.perf_counter()
        for i in range(20_000):
            m.set(i * 10, i * 10 + 5, "ab"[i % 2])
        for _ in range(20_000):
            k = rng.randrange(200_000)
            m.set(k, k + 3, "c")
            m.get(k)
        self.assertLess(time.perf_counter() - start, 6)
''',
    [("does_not_join", RANGES.replace("and self._rows[at - 1][2] == value", "and False"))],
)


STARTERS = [
    "def next_run(expr, after):\n    raise NotImplementedError\n",
    "def satisfies(version, range_):\n    raise NotImplementedError\n",
    "def full_match(pattern, text):\n    raise NotImplementedError\n",
    "def parse(text):\n    raise NotImplementedError\n",
    "def evaluate(cells):\n    raise NotImplementedError\n",
    "class RangeMap:\n    pass\n",
]


def passes(code, tests):
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        (folder / "solution.py").write_text(code, encoding="utf-8")
        (folder / "test_solution.py").write_text(tests, encoding="utf-8")
        done = subprocess.run([sys.executable, "-m", "unittest", "test_solution"], cwd=folder, capture_output=True, text=True, timeout=60)
        return done.returncode == 0, done.stderr[-1500:]


def main():
    tasks, hidden = [], []
    for i, (t, starter) in enumerate(zip(TASKS, STARTERS, strict=True)):
        ok, log = passes(t["reference"], t["tests"])
        assert ok, f"reference fails: {t['title']}\n{log}"
        for name, code in t["mutants"]:
            assert code.strip() + "\n" != t["reference"], f"mutant {name} changes nothing"
            assert not passes(code.strip() + "\n", t["tests"])[0], f"mutant passes: {name}"
        print("ok", t["title"])
        tasks.append(dict(task_ref=f"t{i}", title=t["title"], category=t["category"], difficulty="hard", origin="synthetic", prompt=t["prompt"], starter_code=starter, constraints=["Use only the Python standard library."]))
        hidden.append(
            dict(
                task_ref=f"t{i}",
                verification_type="python_exec",
                verification_spec=dict(
                    mode="implement",
                    task_id=f"hard_{i}",
                    starter_code=starter,
                    hidden_tests=t["tests"],
                    mutants=[dict(name=n, code=c.strip() + "\n") for n, c in t["mutants"]],
                    timeout_secs=40,
                ),
                reference_solution=t["reference"],
            )
        )
    out = dict(
        format="palinex-benchmark-v1",
        benchmark=dict(name="Hard Python tests", description="Six demanding Python tasks with exact rules. Hidden unit tests check every answer.", version="1", origin="synthetic", language="Python"),
        tasks=tasks,
        hidden_tests=hidden,
    )
    target = pathlib.Path(__file__).resolve().parents[2] / "crates/palinex-core/assets" / "hard-python-tests.json"
    target.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print("wrote", target)


if __name__ == "__main__":
    main()
