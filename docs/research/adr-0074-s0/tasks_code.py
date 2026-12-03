# Code-fix tasks for the ADR 0074 S0 harness. Each task has a buggy module shown to the model,
# hidden tests run against the model's answer, and a reference solution used only to validate the oracle.
TEST_PRELUDE = """
import sys, os
sys.path.insert(0, os.getcwd())
T = []
def case(f):
    T.append(f); return f
class Clock:
    def __init__(self, t=0.0): self.t = t
    def __call__(self): return self.t
def _run():
    ok = 0
    for f in T:
        try:
            f(); ok += 1
        except BaseException as e:
            print("FAIL", f.__name__, type(e).__name__, str(e)[:80])
    print("RESULT %d/%d" % (ok, len(T)))
"""

# ---------------------------------------------------------------- C1 TTL cache
C1_BUGGY = r"""import time

class TTLCache:
    def __init__(self, capacity, ttl, clock=time.monotonic):
        self.capacity = capacity
        self.ttl = ttl
        self.clock = clock
        self._data = {}    # key -> [value, stored_at]
        self._order = []   # keys, oldest first

    def get(self, key, default=None):
        item = self._data.get(key)
        if item is None:
            return default
        if self.clock() - item[1] > self.ttl:
            self.delete(key)
            return default
        item[1] = self.clock()
        return item[0]

    def put(self, key, value):
        if len(self._data) >= self.capacity and key not in self._data:
            oldest = self._order.pop(0)
            del self._data[oldest]
        if key not in self._data:
            self._order.append(key)
        self._data[key] = [value, self.clock()]

    def delete(self, key):
        if key in self._data:
            del self._data[key]
            return True
        return False

    def __len__(self):
        return len(self._data)

    def __contains__(self, key):
        return key in self._data
"""
C1_SPEC = r"""Fix `TTLCache` so it meets this specification. Return the complete corrected module.

- `TTLCache(capacity, ttl, clock=time.monotonic)`. `capacity` must be >= 1 and `ttl` must be > 0, otherwise raise `ValueError`.
- An entry stored at time `s` is expired when `clock() - s >= ttl`. Expired entries behave as absent everywhere: `get`, `in`, `len`, `delete` and eviction.
- `put(key, value)` stores the value, resets the entry's expiry clock to now, and makes it the most recently used. Updating an existing live key never evicts anything.
- `get(key, default=None)` returns the value of a live entry and makes it the most recently used. It does NOT extend the entry's expiry. An expired or missing key returns `default`.
- When `put` adds a new key and the number of LIVE entries is already `capacity`, evict the least recently used live entry. Expired entries are discarded first and never count toward capacity.
- `delete(key)` returns True if a live entry was removed, otherwise False.
- `len(cache)` counts live entries only. `key in cache` tests for a live entry and does not change recency.
"""
C1_REF = r"""import time
from collections import OrderedDict

class TTLCache:
    def __init__(self, capacity, ttl, clock=time.monotonic):
        if capacity < 1:
            raise ValueError("capacity")
        if ttl <= 0:
            raise ValueError("ttl")
        self.capacity = capacity
        self.ttl = ttl
        self.clock = clock
        self._d = OrderedDict()

    def _purge(self):
        now = self.clock()
        for k in [k for k, (v, s) in self._d.items() if now - s >= self.ttl]:
            del self._d[k]

    def get(self, key, default=None):
        self._purge()
        if key not in self._d:
            return default
        self._d.move_to_end(key)
        return self._d[key][0]

    def put(self, key, value):
        self._purge()
        if key in self._d:
            del self._d[key]
        elif len(self._d) >= self.capacity:
            self._d.popitem(last=False)
        self._d[key] = (value, self.clock())

    def delete(self, key):
        self._purge()
        if key in self._d:
            del self._d[key]
            return True
        return False

    def __len__(self):
        self._purge()
        return len(self._d)

    def __contains__(self, key):
        self._purge()
        return key in self._d
"""
C1_TESTS = r"""
from solution import TTLCache
@case
def t_ctor():
    for a in ((0, 1), (1, 0), (1, -1)):
        try: TTLCache(*a)
        except ValueError: continue
        raise AssertionError("no ValueError")
@case
def t_expiry_boundary():
    c = Clock(); k = TTLCache(2, 10, c); k.put("a", 1)
    c.t = 9.99; assert k.get("a") == 1
    c.t = 10.0; assert k.get("a") is None and "a" not in k
@case
def t_get_does_not_extend():
    c = Clock(); k = TTLCache(2, 10, c); k.put("a", 1)
    c.t = 6; assert k.get("a") == 1
    c.t = 11; assert k.get("a", "d") == "d"
@case
def t_put_resets_expiry():
    c = Clock(); k = TTLCache(2, 10, c); k.put("a", 1)
    c.t = 8; k.put("a", 2)
    c.t = 15; assert k.get("a") == 2
@case
def t_lru_not_fifo():
    c = Clock(); k = TTLCache(2, 100, c); k.put("a", 1); k.put("b", 2)
    assert k.get("a") == 1
    k.put("c", 3)
    assert "b" not in k and "a" in k and "c" in k
@case
def t_update_no_evict():
    c = Clock(); k = TTLCache(2, 100, c); k.put("a", 1); k.put("b", 2)
    k.put("a", 9)
    assert len(k) == 2 and k.get("b") == 2 and k.get("a") == 9
@case
def t_expired_not_counted_for_capacity():
    c = Clock(); k = TTLCache(2, 10, c); k.put("a", 1)
    c.t = 5; k.put("b", 2)
    c.t = 10; k.put("c", 3)
    assert k.get("b") == 2 and k.get("c") == 3 and "a" not in k
@case
def t_len_live_only():
    c = Clock(); k = TTLCache(3, 10, c); k.put("a", 1); c.t = 5; k.put("b", 2)
    c.t = 12; assert len(k) == 1
@case
def t_delete_semantics():
    c = Clock(); k = TTLCache(3, 10, c); k.put("a", 1)
    assert k.delete("a") is True and k.delete("a") is False
    k.put("b", 1); c.t = 20
    assert k.delete("b") is False
@case
def t_delete_then_fill():
    c = Clock(); k = TTLCache(2, 100, c); k.put("a", 1); k.put("b", 2)
    assert k.delete("a")
    k.put("c", 3); k.put("d", 4)
    assert len(k) == 2 and "b" not in k and "c" in k and "d" in k
@case
def t_contains_no_recency():
    c = Clock(); k = TTLCache(2, 100, c); k.put("a", 1); k.put("b", 2)
    assert "a" in k
    k.put("c", 3)
    assert "a" not in k and "b" in k
@case
def t_none_value():
    c = Clock(); k = TTLCache(2, 10, c); k.put("a", None)
    assert "a" in k and k.delete("a") is True
"""

# ---------------------------------------------------------------- C2 token bucket
C2_BUGGY = r"""import time

class TokenBucket:
    def __init__(self, rate, capacity, clock=time.monotonic):
        self.rate = rate
        self.capacity = capacity
        self.clock = clock
        self.tokens = capacity
        self.last = clock()

    def _refill(self):
        now = self.clock()
        self.tokens += int((now - self.last) * self.rate)

    def try_acquire(self, n=1):
        self._refill()
        self.tokens -= n
        if self.tokens < 0:
            return False
        self.last = self.clock()
        return True

    def wait_time(self, n=1):
        return n / self.rate

    def available(self):
        self._refill()
        return self.tokens
"""
C2_SPEC = r"""Fix `TokenBucket` so it meets this specification. Return the complete corrected module.

- `TokenBucket(rate, capacity, clock=time.monotonic)`: `rate` is tokens per second and `capacity` is the maximum tokens held. Both must be > 0, otherwise raise `ValueError`. The bucket starts full.
- Refill is continuous and fractional: tokens grow by `elapsed * rate` and never exceed `capacity`.
- If the clock goes backwards (`now < last`), refill nothing, never go negative, and measure later refills from the new, earlier time.
- `try_acquire(n=1)`: `n` must be > 0 and <= `capacity`, otherwise raise `ValueError`. If at least `n` tokens are available, take them and return True. Otherwise return False and take nothing. A failed call must not lose or double-count refill.
- `wait_time(n=1)`: seconds until `n` tokens are available, 0.0 if they already are. Same `n` validation. It does not take tokens.
- `available()`: the current token count as a float after refill. It does not take tokens.
"""
C2_REF = r"""import time

class TokenBucket:
    def __init__(self, rate, capacity, clock=time.monotonic):
        if rate <= 0 or capacity <= 0:
            raise ValueError("rate/capacity")
        self.rate = rate
        self.capacity = capacity
        self.clock = clock
        self.tokens = float(capacity)
        self.last = clock()

    def _refill(self):
        now = self.clock()
        if now > self.last:
            self.tokens = min(float(self.capacity), self.tokens + (now - self.last) * self.rate)
        self.last = now

    def _check(self, n):
        if n <= 0 or n > self.capacity:
            raise ValueError("n")

    def try_acquire(self, n=1):
        self._check(n)
        self._refill()
        if self.tokens >= n:
            self.tokens -= n
            return True
        return False

    def wait_time(self, n=1):
        self._check(n)
        self._refill()
        if self.tokens >= n:
            return 0.0
        return (n - self.tokens) / self.rate

    def available(self):
        self._refill()
        return self.tokens
"""
C2_TESTS = r"""
from solution import TokenBucket
def close(a, b): return abs(a - b) < 1e-9
@case
def t_ctor():
    for a in ((0, 1), (1, 0), (-1, 5)):
        try: TokenBucket(*a)
        except ValueError: continue
        raise AssertionError("no ValueError")
@case
def t_starts_full_and_takes():
    c = Clock(); b = TokenBucket(1, 5, c)
    assert b.try_acquire(5) is True and b.try_acquire(1) is False
@case
def t_fractional_refill():
    c = Clock(); b = TokenBucket(2, 10, c); b.try_acquire(10)
    c.t = 0.25; assert close(b.available(), 0.5)
    c.t = 0.5; assert close(b.available(), 1.0) and b.try_acquire(1) is True
@case
def t_cap():
    c = Clock(); b = TokenBucket(5, 10, c); b.try_acquire(4)
    c.t = 1000; assert close(b.available(), 10)
@case
def t_failed_no_take():
    c = Clock(); b = TokenBucket(1, 10, c); b.try_acquire(8)
    assert b.try_acquire(5) is False and close(b.available(), 2)
@case
def t_failed_no_double_refill():
    c = Clock(); b = TokenBucket(1, 10, c); b.try_acquire(10)
    c.t = 1.5
    assert b.try_acquire(2) is False
    c.t = 2.0
    assert b.try_acquire(2) is True and close(b.available(), 0)
@case
def t_backwards_clock():
    c = Clock(100.0); b = TokenBucket(1, 10, c); b.try_acquire(10)
    c.t = 90.0
    assert close(b.available(), 0)
    c.t = 92.0
    assert close(b.available(), 2)
@case
def t_wait_time():
    c = Clock(); b = TokenBucket(2, 10, c); b.try_acquire(10)
    assert close(b.wait_time(1), 0.5) and close(b.wait_time(4), 2.0)
    c.t = 1.0
    assert close(b.wait_time(2), 0.0) and close(b.wait_time(3), 0.5)
@case
def t_n_validation():
    c = Clock(); b = TokenBucket(1, 3, c)
    for bad in (0, -1, 4):
        for f in (b.try_acquire, b.wait_time):
            try: f(bad)
            except ValueError: continue
            raise AssertionError("no ValueError")
@case
def t_wait_time_pure():
    c = Clock(); b = TokenBucket(1, 3, c); b.try_acquire(3)
    b.wait_time(2); b.wait_time(2)
    assert close(b.available(), 0)
@case
def t_float_n():
    c = Clock(); b = TokenBucket(1, 3, c)
    assert b.try_acquire(0.5) is True and close(b.available(), 2.5)
"""

# ---------------------------------------------------------------- C3 semver
C3_BUGGY = r"""import re

_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?$")

def parse(v):
    m = _RE.match(v)
    if not m:
        raise ValueError(v)
    major, minor, patch, pre, build = m.groups()
    return (int(major), int(minor), int(patch), pre or "", build or "")

def compare(a, b):
    pa, pb = parse(a), parse(b)
    if pa < pb:
        return -1
    if pa > pb:
        return 1
    return 0

def sort_versions(versions):
    return sorted(versions, key=parse)
"""
C3_SPEC = r"""Fix this semantic-version module so it meets this specification. Return the complete corrected module.

- Format: `MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`. MAJOR, MINOR, PATCH are non-negative integers without leading zeros ("0" is fine, "01" is invalid). No leading "v", no whitespace. Anything else raises `ValueError`.
- PRERELEASE is one or more dot-separated identifiers of `[0-9A-Za-z-]`. No identifier may be empty. A purely numeric identifier must not have leading zeros. BUILD is one or more dot-separated non-empty identifiers of `[0-9A-Za-z-]` (leading zeros allowed there).
- `parse(v)` returns `(major, minor, patch, prerelease_identifiers)` where `prerelease_identifiers` is a tuple of strings (an empty tuple when there is no prerelease). Build metadata is not returned.
- `compare(a, b)` returns -1, 0 or 1 following SemVer 2.0.0 precedence: compare major, minor, patch numerically. A version with a prerelease is lower than the same version without one. Two prereleases compare identifier by identifier from the left: numeric identifiers compare numerically, alphanumeric identifiers compare lexically in ASCII order, a numeric identifier is lower than an alphanumeric one, and if all shared identifiers are equal the one with more identifiers is higher. Build metadata is ignored, so `1.0.0+a` and `1.0.0+b` compare equal.
- `sort_versions(versions)` returns the versions as a new list in ascending precedence. Versions of equal precedence keep their input order.
"""
C3_REF = r"""import re
from functools import cmp_to_key

_NUM = r"(0|[1-9][0-9]*)"
_PRE_ID = r"(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
_RE = re.compile(r"^" + _NUM + r"\." + _NUM + r"\." + _NUM + r"(?:-(" + _PRE_ID + r"(?:\." + _PRE_ID + r")*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$")

def parse(v):
    if not isinstance(v, str):
        raise ValueError(v)
    m = _RE.match(v)
    if not m or v != v.strip():
        raise ValueError(v)
    major, minor, patch, pre, _build = m.groups()
    return (int(major), int(minor), int(patch), tuple(pre.split(".")) if pre else ())

def _cmp_id(x, y):
    xn, yn = x.isdigit(), y.isdigit()
    if xn and yn:
        return (int(x) > int(y)) - (int(x) < int(y))
    if xn:
        return -1
    if yn:
        return 1
    return (x > y) - (x < y)

def compare(a, b):
    pa, pb = parse(a), parse(b)
    if pa[:3] != pb[:3]:
        return -1 if pa[:3] < pb[:3] else 1
    ia, ib = pa[3], pb[3]
    if not ia and not ib:
        return 0
    if not ia:
        return 1
    if not ib:
        return -1
    for x, y in zip(ia, ib):
        c = _cmp_id(x, y)
        if c:
            return c
    return (len(ia) > len(ib)) - (len(ia) < len(ib))

def sort_versions(versions):
    return sorted(versions, key=cmp_to_key(compare))
"""
C3_TESTS = r"""
from solution import parse, compare, sort_versions
@case
def t_parse():
    assert parse("1.2.3") == (1, 2, 3, ())
    assert parse("1.2.3-alpha.1+b.5") == (1, 2, 3, ("alpha", "1"))
    assert parse("0.0.0-0") == (0, 0, 0, ("0",))
@case
def t_invalid():
    for bad in ("01.2.3", "1.02.3", "1.2.03", "1.2", "v1.2.3", " 1.2.3", "1.2.3 ", "1.2.3-", "1.2.3-a..b", "1.2.3-01", "1.2.3+", "1.2.3+a..b", "1.2.3-a_b", "1.2.3.4", ""):
        try: parse(bad)
        except ValueError: continue
        raise AssertionError("accepted " + repr(bad))
@case
def t_valid_edge():
    assert parse("1.2.3-0a")[3] == ("0a",)
    assert parse("1.2.3-a-b.0")[3] == ("a-b", "0")
    assert parse("1.2.3+001")[:3] == (1, 2, 3)
@case
def t_numeric_core():
    assert compare("1.10.0", "1.9.0") == 1 and compare("2.0.0", "10.0.0") == -1
@case
def t_prerelease_lower():
    assert compare("1.0.0-rc.1", "1.0.0") == -1 and compare("1.0.0", "1.0.0-rc.1") == 1
@case
def t_numeric_ids_numeric():
    assert compare("1.0.0-alpha.2", "1.0.0-alpha.11") == -1
@case
def t_numeric_lt_alnum():
    assert compare("1.0.0-1", "1.0.0-alpha") == -1 and compare("1.0.0-alpha", "1.0.0-1") == 1
@case
def t_longer_higher():
    assert compare("1.0.0-alpha", "1.0.0-alpha.1") == -1
@case
def t_ascii_order():
    assert compare("1.0.0-Beta", "1.0.0-alpha") == -1 and compare("1.0.0-a-b", "1.0.0-a") == 1
@case
def t_build_ignored():
    assert compare("1.0.0+a", "1.0.0+b") == 0 and compare("1.0.0-x+z", "1.0.0-x") == 0
@case
def t_spec_chain():
    chain = ["1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0"]
    assert sort_versions(list(reversed(chain))) == chain
@case
def t_sort_stable_new_list():
    src = ["1.0.0+b", "1.0.0+a", "0.9.0"]
    out = sort_versions(src)
    assert out == ["0.9.0", "1.0.0+b", "1.0.0+a"] and out is not src and src[0] == "1.0.0+b"
"""

CODE_TASKS = [
    dict(id="C1", cat="code", title="TTL cache", buggy=C1_BUGGY, spec=C1_SPEC, ref=C1_REF, tests=C1_TESTS),
    dict(id="C2", cat="code", title="token bucket", buggy=C2_BUGGY, spec=C2_SPEC, ref=C2_REF, tests=C2_TESTS),
    dict(id="C3", cat="code", title="semver", buggy=C3_BUGGY, spec=C3_SPEC, ref=C3_REF, tests=C3_TESTS),
]
