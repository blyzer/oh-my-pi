#!/usr/bin/env python3
# MEASUREMENT ONLY, not CI: summarises one phase of scripts/measure-test-build.sh (see docs/research/ci-build-size-triage.md).
import collections, hashlib, json, os, re, sys

phase, wall, links, lst, html, focus = sys.argv[1:7]
try:
    suites = json.load(open(lst))['rust-suites']
except Exception as e:
    print('MEASURE phase=%s list-parse-failed %r' % (phase, e))
    suites = {}
by_path, by_base = {}, {}
per = collections.defaultdict(lambda: dict(bins=0, tests=0, ignored=0, size=0, link_ms=0))
names = []
for bid, s in suites.items():
    pkg = bid.split('::')[0]
    path = s['binary-path']
    tc = s.get('testcases', {})
    by_path[path] = pkg
    by_base[os.path.basename(path)] = pkg
    p = per[pkg]
    p['bins'] += 1
    p['tests'] += len(tc)
    p['ignored'] += sum(1 for t in tc.values() if t.get('ignored'))
    p['size'] += os.path.getsize(path) if os.path.exists(path) else 0
    if pkg == focus:
        for n in tc:
            if bid == focus + '::it':
                f, _, rest = n.partition('::')
            elif '::' in bid:
                f, rest = bid.split('::', 1)[1], n
            else:
                f, rest = '(lib)', n
            names.append(f + '::' + rest)
other_ms, other_n, longest = 0, 0, []
try:
    for line in open(links):
        parts = line.rstrip('\n').split(' ', 2)
        if len(parts) < 3:
            continue
        ms, out = int(parts[0]), parts[2]
        pkg = by_path.get(out) or by_base.get(os.path.basename(out))
        if pkg:
            per[pkg]['link_ms'] += ms
            longest.append((ms, os.path.basename(out)))
        else:
            other_ms += ms
            other_n += 1
except Exception as e:
    print('MEASURE phase=%s links-parse-failed %r' % (phase, e))
unit_by_pkg = collections.defaultdict(float)
units, unit_sum = 0, 0.0
try:
    data = json.loads(re.search(r'const UNIT_DATA = (\[.*?\]);\n', open(html).read(), re.S).group(1))
    units = len(data)
    for u in data:
        unit_sum += u['duration']
        unit_by_pkg[u['name']] += u['duration']
except Exception as e:
    print('MEASURE phase=%s timing-parse-failed %r' % (phase, e))
tot = collections.Counter()
for pkg, p in sorted(per.items()):
    tot.update(p)
    print('MEASURE phase=%s pkg=%s bins=%d tests=%d ignored=%d size_mb=%.1f link_s=%.1f unit_s=%.1f' % (
        phase, pkg, p['bins'], p['tests'], p['ignored'], p['size'] / 1e6, p['link_ms'] / 1000, unit_by_pkg.get(pkg, 0)))
print('MEASURE phase=%s TOTAL wall_s=%s bins=%d tests=%d ignored=%d size_mb=%.1f test_link_s=%.1f other_link_n=%d other_link_s=%.1f units=%d unit_sum_s=%.1f' % (
    phase, wall, tot['bins'], tot['tests'], tot['ignored'], tot['size'] / 1e6, tot['link_ms'] / 1000, other_n, other_ms / 1000, units, unit_sum))
for ms, name in sorted(longest, reverse=True)[:5]:
    print('MEASURE phase=%s longlink ms=%d %s' % (phase, ms, name))
names.sort()
print('MEASURE phase=%s focus=%s focus_names=%d names_sha256=%s' % (phase, focus, len(names), hashlib.sha256('\n'.join(names).encode()).hexdigest()))
