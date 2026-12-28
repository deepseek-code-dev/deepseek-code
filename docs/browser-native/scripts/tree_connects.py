# Groups inet connect() calls in an strace -f log by process tree: harness, dcl (and its children) or Chrome.
# Usage: python3 -I tree_connects.py TRACE
import re, sys, collections
parent = {}; exe = {}
lines = open(sys.argv[1]).read().splitlines()
for l in lines:
    m = re.match(r'(\d+) +(clone3?|vfork|fork)\(.*= (\d+)$', l) or re.match(r'(\d+) +<\.\.\. (clone3?|vfork|fork) resumed>.*= (\d+)$', l)
    if m: parent[int(m.group(3))] = int(m.group(1))
    m = re.match(r'(\d+) +execve\("([^"]+)".* = 0', l) or None
for l in lines:
    m = re.match(r'(\d+) +execve\("([^"]+)"', l)
    if m and 'ENOENT' not in l: exe.setdefault(int(m.group(1)), m.group(2))
def label(pid):
    p = pid
    while p is not None:
        e = exe.get(p, '')
        if '/opt/cft/' in e: return 'chrome'
        if e.endswith('/dcl'): return 'dcl'
        p = parent.get(p)
    return 'harness'
c = collections.Counter()
for l in lines:
    m = re.match(r'(\d+) +connect\(\d+, \{sa_family=AF_INET6?, sin6?_port=htons\((\d+)\), (?:sin_addr=inet_addr|inet_pton\(AF_INET6, )\("([^"]+)"', l)
    if m: c[(label(int(m.group(1))), m.group(3), int(m.group(2)))] += 1
for k, v in sorted(c.items()): print(v, *k)
