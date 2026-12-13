"""Linux dcl --print RSS regression. Pass a release binary; no upstream access."""

import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
import tempfile
import threading


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        size = int(self.headers['Content-Length'])
        body = json.loads(self.rfile.read(size))
        if self.path == '/v1/responses/compact':
            self.server.compactions += 1
            result = {'object': 'response.compaction', 'output': [
                {'type': 'compaction', 'encrypted_content': 'fixture-context'}]}
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(json.dumps(result).encode())
            return
        if not body.get('tools'):
            self.send_error(400)
            return
        self.server.count += 1
        n = self.server.count
        if any('benchmark output' in item.get('output', '') for item in body['input']):
            self.server.with_output += 1
        if n == 1 or n % 10 == 0:
            stats = Path(f'/proc/{self.server.pid}/smaps_rollup').read_text().splitlines()
            rss = int(next(line for line in stats if line.startswith('Rss:')).split()[1])
            self.server.samples[n] = rss
            print(f'{n}: {rss} KiB RSS; input {size} bytes; compacts {self.server.compactions}', flush=True)
        rid = f'resp_{n}'
        if n < 300:
            output = [
                {'type': 'reasoning', 'id': f'rs_{n}', 'summary': [], 'encrypted_content': 'R' * 4096},
                {'type': 'function_call', 'name': 'Read', 'status': 'completed', 'id': f'fc_{n}',
                 'call_id': f'call_{n}', 'arguments': json.dumps({'file_path': 'sample.txt', 'limit': 200+n})},
            ]
            events = [{'type': 'response.output_item.done', 'item': item, 'output_index': i}
                      for i, item in enumerate(output)]
        else:
            output = [{'type': 'message', 'role': 'assistant', 'status': 'completed',
                       'content': [{'type': 'output_text', 'text': 'BENCH_DONE'}]}]
            events = [{'type': 'response.output_text.delta', 'delta': 'BENCH_DONE'}]
        events.insert(0, {'type': 'response.created', 'response': {'id': rid, 'output': []}})
        events.append({'type': 'response.completed', 'response': {'id': rid, 'status': 'completed', 'output': output}})
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for event in events:
            self.wfile.write(f'data: {json.dumps(event)}\n\n'.encode())


def run(binary, root, server):
    work = root / 'work'
    work.mkdir()
    (work / 'sample.txt').write_text(''.join(f'{i} ' + 'benchmark output ' * 14 + '\n' for i in range(192)))
    data = root / 'data'
    (data / 'config').mkdir(parents=True)
    model = dict(id='gpt-5.4', name='Fixture', api='openai-codex-responses', enabled=True,
                 context_window=2_000_000, max_tokens=4096, supports_web_search=False)
    config = dict(id='fixture', name='Fixture', base_url=f'http://127.0.0.1:{server.server_port}/v1',
                  api_key='fixture', api_format='openai', builtin_id='openai', enabled=True, models=[model])
    (data / 'config/providers.json').write_text(json.dumps([config]))
    cmd = [binary, '--print', '--output-format', 'stream-json', '--yolo', '--record-requests',
           '--data-dir', data, '--coordination-dir', root / 'coord', '--path', work,
           '--provider', 'fixture', '--model', model['id'], 'Read the samples']
    env = dict(HOME=str(root), PATH=os.environ['PATH'], DEEPSEEK_CODE_RESPONSES_TRANSPORT='http')
    server.count = server.compactions = server.with_output = 0
    server.samples = {}
    with subprocess.Popen(cmd, env=env, cwd=work, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as child:
        server.pid = child.pid
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            out, _ = child.communicate(timeout=1800)
        finally:
            if child.poll() is None:
                child.kill()
            server.shutdown()
            thread.join()
        assert child.returncode == 0 and b'BENCH_DONE' in out, out[-500:]
    assert server.count == 300 and server.with_output >= 280 and server.compactions > 0
    records = data / 'diagnostics/request-records'
    assert len(list(records.glob('*/*.request.json'))) >= 300
    assert any(json.loads(p.read_bytes())['completed'] for p in records.glob('*/compaction-*.json'))
    # The active context varies across compaction boundaries. Allow headroom for
    # one full window and its wire copies, not one more heap per fifty requests.
    growth = server.samples[300] - server.samples[50]
    assert growth < 64 * 1024, f'RSS grew by {growth} KiB after warmup'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    args = parser.parse_args()
    scratch = Path(__file__).resolve().parents[1] / 'temp'
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch) as tmp, HTTPServer(('127.0.0.1', 0), Provider) as http:
        run(args.binary.resolve(), Path(tmp), http)
