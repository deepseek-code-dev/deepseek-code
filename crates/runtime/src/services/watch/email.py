"""Read only envelope headers. Return an opaque cursor and hashes, never mail text."""
import email.parser
import email.utils
import hashlib
import imaplib
import json
import os
from pathlib import Path
import ssl
import sys

domain, maildir, raw = sys.argv[1:]
cursor = json.loads(raw)
events = []


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def inspect(headers, fallback):
    message = email.parser.BytesHeaderParser().parsebytes(headers)
    sender = email.utils.parseaddr(message.get('From', ''))[1]
    host = sender.rpartition('@')[2].lower()
    if '@' in sender and (host == domain or host.endswith('.' + domain)):
        events.append(digest(message.get('Message-ID', '').strip() or fallback))


def scan_maildir():
    # Reading mail moves it from new to cur and changes ctime, not mtime. Keep
    # identities at the high-water mark for filesystems with coarse timestamps.
    previous, keys = cursor or [0, []]
    latest, newest = previous, set(keys)
    known = set(keys)
    for subdir in ('new', 'cur'):
        for path in (Path(maildir) / subdir).iterdir():
            if path.is_symlink() or not path.is_file():
                continue
            stamp = path.stat().st_mtime_ns
            if stamp < previous:
                continue
            name = path.name.split(':')[0]
            key = digest(name)
            if stamp > latest:
                latest, newest = stamp, set()
            if stamp == latest:
                newest.add(key)
            if cursor is not None and (stamp > previous or key not in known):
                with path.open('rb') as stream:
                    headers = bytearray()
                    while len(headers) < 65536:
                        line = stream.readline(65536 - len(headers))
                        if not line.strip():
                            break
                        headers.extend(line)
                inspect(bytes(headers), name)
    return [latest, sorted(newest)]


def ok(response):
    status, data = response
    if status != 'OK':
        raise ValueError('IMAP request failed')
    return data


def scan_imap():
    with imaplib.IMAP4_SSL(os.environ['HOST'], ssl_context=ssl.create_default_context(), timeout=15) as client:
        ok(client.login(os.environ['USER'], os.environ['PASSWORD']))
        ok(client.select('INBOX', readonly=True))
        generation = int(client.response('UIDVALIDITY')[1][0])
        upper = int(client.response('UIDNEXT')[1][0]) - 1
        if cursor is None or generation != cursor[0]:
            return [generation, upper]
        if cursor[1] >= upper:
            return cursor
        # Bounded batches. Do not advance past a failed fetch.
        uids = ok(client.uid('search', None, 'UID', f'{cursor[1]+1}:{upper}'))[0].split()
        for uid in uids[:100]:
            rows = ok(client.uid('fetch', uid, '(BODY.PEEK[HEADER.FIELDS (FROM MESSAGE-ID)])'))
            for row in rows:
                if isinstance(row, tuple):
                    inspect(row[1], f'{generation}:{uid.decode()}')
        return [generation, int(uids[99]) if len(uids) > 100 else upper]


print(json.dumps([scan_maildir() if maildir else scan_imap(), events]))
