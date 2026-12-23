"""Local stdio fixture: the hover value identifies the serving process."""
import json
import os
import sys

stream = sys.stdin.buffer
while True:
    header = stream.readline()
    if not header:
        break
    size = int(header.split(b':')[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(size))
    if msg.get('method') == 'exit':
        break
    if 'id' not in msg:
        continue
    result = None
    if msg.get('method') == 'initialize':
        result = {'capabilities': {'definitionProvider': True, 'hoverProvider': True}}
    if msg.get('method') == 'textDocument/definition':
        pos = {'line': 0, 'character': 3}
        result = {'uri': msg['params']['textDocument']['uri'], 'range': {'start': pos, 'end': pos}}
    if msg.get('method') == 'textDocument/hover':
        result = {'contents': str(os.getpid())}
    body = json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
