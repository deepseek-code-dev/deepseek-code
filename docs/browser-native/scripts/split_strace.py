"""Split `strace -f -e trace=execve,connect,clone,clone3,vfork,fork` output by process tree.

Every task that exec'd a Chrome binary, and every task it created, counts as
Chrome; everything else belongs to the controlling process (test or dcl).
Prints connection targets and executed programs per side.
Usage: python3 -I split_strace.py TRACE CHROME_DIR
"""
import collections, re, sys

trace, chrome_dir = sys.argv[1], sys.argv[2]
parent, chrome, events = {}, set(), []
for line in open(trace, errors="replace"):
    m = re.match(r"(\d+)\s+(.*)", line)
    if not m:
        continue
    tid, rest = int(m[1]), m[2]
    events.append((tid, rest))
    c = re.search(r"(?:clone3?|vfork|fork)\b.*= (\d+)$", rest)
    if c and ("clone" in rest or "fork" in rest):
        parent[int(c[1])] = tid
    if rest.startswith(f'execve("{chrome_dir}'):
        chrome.add(tid)

def side(tid):
    seen = set()
    while tid is not None and tid not in seen:
        if tid in chrome:
            return "chrome"
        seen.add(tid)
        tid = parent.get(tid)
    return "controller"

conns, execs = collections.Counter(), collections.Counter()
for tid, rest in events:
    m = re.match(r'connect\(.*?(?:sin6?_addr=inet_(?:addr|pton)\((?:AF_INET6, )?"([^"]+)"\)|sun_path="([^"]+)")', rest)
    if m:
        conns[(side(tid), m[1] or m[2])] += 1
    m = re.match(r'execve\("([^"]+)"(?:.*= (-?\d+))?', rest)
    if m:
        execs[(side(tid), m[1], "ok" if m[2] in ("0", None) else "failed")] += 1
print("== executed programs (side, path, result): count")
for key, n in sorted(execs.items()):
    print(n, key)
print("== connections (side, address): count")
for key, n in sorted(conns.items()):
    print(n, key)
