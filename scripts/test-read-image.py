"""Check a dcl binary's actual tool-result requests against a loopback provider."""

import argparse
import base64
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import struct
import subprocess
import threading
import uuid
import zlib


BAD = b'\x89PNG\r\n\x1a\nfake'  # brush_shell's synthetic screenshot
CALLS = {'read_bad': 'broken.png', 'read_good': 'pixel.png', 'read_text': 'note.txt'}
NOTE = 'text-result-sentinel'
DONE = 'fixture finished'


def chunk(kind, data):
    return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))


GOOD = (BAD[:8] + chunk(b'IHDR', struct.pack('>IIBBBBB', 1, 1, 8, 0, 0, 0, 0))
        + chunk(b'IDAT', zlib.compress(b'\x00\x80')) + chunk(b'IEND', b''))


def events(api, reads):
    calls = [(key, json.dumps({'file_path': path})) for key, path in CALLS.items()] if reads else []
    if api == 'openai-responses':
        items = [dict(type='function_call', id='fc_' + key, call_id=key, name='Read', arguments=args)
                 for key, args in calls]
        frames = [dict(type='response.output_item.done', item=item, output_index=i) for i, item in enumerate(items)]
        if not reads:
            items = [dict(type='message', role='assistant', content=[dict(type='output_text', text=DONE)])]
            frames.append(dict(type='response.output_text.delta', delta=DONE))
        return frames + [dict(type='response.completed', response=dict(id='resp', status='completed', output=items))]
    if api == 'openai-completions':
        delta = dict(tool_calls=[dict(index=i, id=key, type='function', function=dict(name='Read', arguments=args))
                                 for i, (key, args) in enumerate(calls)]) if reads else dict(content=DONE)
        return [dict(choices=[dict(index=0, delta=delta, finish_reason=None)]),
                dict(choices=[dict(index=0, delta={}, finish_reason='tool_calls' if reads else 'stop')])]
    frames = [dict(type='message_start', message=dict(id='msg', type='message', role='assistant',
                   model='fixture', content=[], usage=dict(input_tokens=10, output_tokens=0)))]
    for i, (key, args) in enumerate(calls or [(None, None)]):
        block = dict(type='tool_use', id=key, name='Read', input={}) if reads else dict(type='text', text='')
        delta = dict(type='input_json_delta', partial_json=args) if reads else dict(type='text_delta', text=DONE)
        frames += [dict(type='content_block_start', index=i, content_block=block),
                   dict(type='content_block_delta', index=i, delta=delta), dict(type='content_block_stop', index=i)]
    return frames + [dict(type='message_delta', delta=dict(stop_reason='tool_use' if reads else 'end_turn'),
                          usage=dict(output_tokens=10)), dict(type='message_stop')]


def objects(value):
    if isinstance(value, list):
        for part in value:
            yield from objects(part)
    elif isinstance(value, dict):
        yield value
        for part in value.values():
            yield from objects(part)


def verify(body):
    pairs, images = [], []
    for row in objects(body.get('messages', body.get('input'))):
        if row.get('type') == 'function_call_output':
            pairs.append((row['call_id'], row['output']))
        elif row.get('role') == 'tool':
            pairs.append((row['tool_call_id'], row['content']))
        elif row.get('type') == 'tool_result':
            pairs.append((row['tool_use_id'], row['content']))
        if row.get('type') in ('input_image', 'image_url', 'image'):
            url = row.get('image_url')
            if isinstance(url, dict):
                url = url['url']
            images.append(url.split(',', 1)[1] if url else row['source']['data'])
    bad = base64.b64encode(BAD).decode()
    assert bad not in json.dumps(body), 'truncated PNG present in tool continuation'
    assert images == [base64.b64encode(GOOD).decode()], f'expected only the good image, got {len(images)} parts'
    assert sorted(key for key, _ in pairs) == sorted(CALLS), 'missing or duplicate tool result IDs'
    results = dict(pairs)
    assert 'invalid image' in str(results['read_bad']).lower(), 'missing recoverable Read error'
    assert 'pixel.png' in str(results['read_good']) and NOTE in str(results['read_text']), 'lost sibling content'


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.count += 1
        try:
            assert self.path.endswith(self.server.endpoint), 'wrong protocol endpoint'
            assert self.server.count <= 3, 'unexpected extra request'
            if self.server.count > 1:
                verify(body)
        except (AssertionError, KeyError, ValueError) as error:
            self.server.error = str(error)
            self.send_error(400, 'invalid request')
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for frame in events(self.server.api, self.server.count == 1):
            self.wfile.write(f'data: {json.dumps(frame)}\n\n'.encode())
        if self.server.api == 'openai-completions':
            self.wfile.write(b'data: [DONE]\n\n')


def run(binary, root, api):
    work, data = root / 'work', root / 'data'
    work.mkdir(parents=True)
    (data / 'config').mkdir(parents=True)
    (work / 'pixel.png').write_bytes(GOOD)
    (work / 'broken.png').write_bytes(BAD)
    (work / 'note.txt').write_text(NOTE)
    fmt = 'anthropic' if api == 'anthropic-messages' else 'openai'
    with HTTPServer(('127.0.0.1', 0), Provider) as http:
        http.api, http.count, http.error = api, 0, None
        http.endpoint = {'openai-responses': '/responses', 'openai-completions': '/chat/completions',
                         'anthropic-messages': '/messages'}[api]
        model = dict(id='fixture', name='Fixture', api=api, enabled=True, input=['text', 'image'],
                     image_mode='preserve', supports_web_search=False, context_window=128000, max_tokens=2048)
        provider = dict(id='local', name='Local', api_format=fmt, builtin_id=fmt, enabled=True,
                        api_key='fixture', base_url=f'http://127.0.0.1:{http.server_port}/v1', models=[model])
        (data / 'config/providers.json').write_text(json.dumps([provider]))
        threading.Thread(target=http.serve_forever, daemon=True).start()
        sid = str(uuid.uuid4())
        try:
            for mode, prompt in [('--session-id', 'Inspect the fixtures.'), ('--resume', 'Continue the check.')]:
                cmd = [binary, '--print', '--path', work, '--data-dir', data, '--coordination-dir', root / 'coord',
                       '--permission-mode', 'dontAsk', '--provider', 'local', '--model', 'fixture', mode, sid, prompt]
                proc = subprocess.run(cmd, cwd=work, env=dict(HOME=str(root), PATH=os.environ['PATH'],
                                      DEEPSEEK_CODE_RESPONSES_TRANSPORT='http'), stdin=subprocess.DEVNULL,
                                      capture_output=True, timeout=45)
                assert not http.error, f'{api} request #{http.count}: mock HTTP 400: {http.error}; dcl exit={proc.returncode}'
                assert proc.returncode == 0 and DONE.encode() in proc.stdout, (
                    f'{api}: requests={http.count}, exit={proc.returncode}: {proc.stderr[-240:].decode(errors="replace")}')
        finally:
            http.shutdown()
        assert http.count == 3
        print(f'{api}: PASS, mixed Read results and fresh-process resume; 3 requests', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('scratch', type=Path, help='new directory for isolated synthetic sessions')
    args = parser.parse_args()
    args.scratch.mkdir(mode=0o700)
    for api in ('openai-responses', 'openai-completions', 'anthropic-messages'):
        run(args.binary.resolve(), args.scratch.resolve() / api, api)
