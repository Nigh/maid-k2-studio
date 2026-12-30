"""Run `python test_studio.py` after building maid-k2-studio:local. Uses a disposable volume."""
from concurrent.futures import ThreadPoolExecutor
from io import BytesIO
from time import monotonic, sleep
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, build_opener, ProxyHandler
import base64
import json
import secrets
import struct
import subprocess
import wave


def docker(*args):
    return subprocess.check_output(['docker', *args], text=True).strip()


def test():
    cid = docker('run', '-d', '--rm', '--cpus=1', '--memory=512m', '--memory-swap=512m',
                 '--read-only', '--cap-drop=ALL', '--security-opt=no-new-privileges',
                 '--tmpfs', '/tmp:rw,noexec,nosuid,nodev,size=16m', '-v', '/data',
                 '-p', '127.0.0.1::8000', 'maid-k2-studio:local')
    try:
        base = 'http://' + docker('port', cid, '8000/tcp')
        http = build_opener(ProxyHandler({}))
        deadline = monotonic() + 30
        while True:
            try:
                with http.open(base + '/health', timeout=2) as r:
                    assert json.load(r)['status'] == 'ok'
                break
            except (URLError, ConnectionError, TimeoutError):
                if monotonic() > deadline or docker('inspect', '-f', '{{.State.Running}}', cid) != 'true':
                    raise
                sleep(.2)
        admin = docker('exec', cid, 'cat', '/data/admin.token')
        docker('exec', cid, 'sh', '-ec', '! command -v node && ! command -v python3 && ! command -v python')
        def usage(label):
            raw = docker('exec', cid, 'cat', '/sys/fs/cgroup/memory.current', '/sys/fs/cgroup/memory.peak', '/sys/fs/cgroup/memory.max', '/sys/fs/cgroup/memory.swap.max', '/sys/fs/cgroup/cpu.max').splitlines()
            current, peak, limit, swap = map(int, raw[:4])
            quota, period = map(int, raw[4].split())
            assert quota == period and swap == 0 and limit == 512 * 2**20 and peak < limit
            print(f'{label}: current={current/2**20:.1f} MiB, peak={peak/2**20:.1f} MiB', flush=True)
        usage('startup')
        def request(path, data=None, *, token=admin, method=None, status=200, stream=False, form=False, cookie=None):
            headers = {'Authorization': 'Bearer ' + token if token is not None else 'Session'}
            if cookie:
                headers['Cookie'] = cookie
            if stream:
                headers['Accept'] = 'application/x-ndjson'
            if data is not None:
                if form:
                    data = urlencode(data).encode()
                else:
                    headers['Content-Type'] = 'application/json'
                    data = json.dumps(data).encode()
            req = Request(base + '/api/' + path, data, headers, method=method)
            try:
                res = http.open(req, timeout=60)
            except HTTPError as e:
                res = e
            with res:
                body = res.read()
                assert res.status == status, (path, res.status, body[:300])
                if res.headers.get_content_type() == 'application/json':
                    return json.loads(body)
                return body, res.headers
        request('history', token='', status=401)
        voice, = request('voices')
        assert set(voice['languages']) == {'zh','en','ja'}
        created = request('tokens', {'name':'test'}, status=201)
        user = created['token']
        request('session', method='POST', token=user, status=403)
        for _ in range(2):
            _, headers = request('session', method='POST', status=204)
            cookie = headers['Set-Cookie'].split(';')[0]
            assert 'HttpOnly' in headers['Set-Cookie'] and 'SameSite=Strict' in headers['Set-Cookie']
            tokens = request('tokens', token=None, cookie=cookie)
            assert [row['id'] for row in tokens] == [created['id']]
            request('tokens', token='wrong', cookie=cookie, status=401)
            request('session', token=None, cookie=cookie, method='DELETE', status=204)
            request('tokens', token=None, cookie=cookie, status=401)
        request('speech', {}, token=user, status=403)
        request('history', token=user, status=403)
        request('tts', {'text':'test','language':'fr'}, token=user, status=400)
        request('tts', {'text':'test','voice':'unknown'}, token=user, status=404)
        for text in [' ', '?!', '文'*301]:
            request('tts', {'text':text}, status=400)
        for lang, text in [('zh','早上好。今天阳光明媚。'),('en','Good morning. How are you?'),('ja','おはようございます。いい天気ですね。')]:
            data = {'text':text, 'voice':voice['id'], 'language':lang}
            before = request('history')['items']
            started = monotonic()
            audio, headers = request('tts', data, token=user, form=True, stream=True)
            elapsed = monotonic() - started
            assert headers.get_content_type() == 'audio/wav' and 'X-Speech-Id' not in headers
            assert request('history')['items'] == before
            raw, headers = request('speech', data, stream=True)
            assert headers.get_content_type() == 'application/x-ndjson'
            events = [json.loads(line) for line in raw.splitlines()]
            assert len(events) == 3, [list(e) for e in events]
            pcm = b''.join(base64.b64decode(e['pcm']) for e in events[:-1])
            item = events[-1]['done']
            hit, headers = request('speech', data, stream=True)
            assert headers.get_content_type() == 'audio/wav' and int(headers['X-Speech-Id']) == item
            assert hit == audio == request(f'history/{item}/wav')[0] == request(f'history/{item}/play',method='POST')[0]
            with wave.open(BytesIO(hit)) as wav:
                assert wav.getparams()[:3] == (1,2,24000)
                assert wav.readframes(wav.getnframes()) == pcm
                assert max(abs(s) for s, in struct.iter_unpack('<h',pcm)) > 1000
                duration = wav.getnframes()/24000
                print(f'{lang}: audio={duration:.2f}s, uncached={elapsed:.3f}s, speed={duration/elapsed:.1f}x')
            usage(lang)
        assert request('history?limit=2')['more']
        with ThreadPoolExecutor(3) as pool:
            outputs = list(pool.map(lambda _: request('speech',{'text':'重庆银行，欢迎使用语音服务。'}),range(3)))
        assert len({h['X-Speech-Id'] for _,h in outputs}) == 1
        assert len(request('history')['items']) == 4
        request('tts',{'language':'en','text':'Dr. Jones paid $3.14 for Zorblaxite and Fribblexium.'})
        request('tts',{'text':'早上好'*100},status=400)
        _, headers = request('session', method='POST', status=204)
        cookie = headers['Set-Cookie'].split(';')[0]
        replacement = secrets.token_hex(6)
        change = {'current': admin, 'new': replacement}
        for token, status in [('', 401), (user, 403)]:
            request('admin/token', change, method='PUT', token=token, status=status)
        request('admin/token', {**change, 'current':'wrong'}, method='PUT', status=403)
        for invalid in [admin, user, 'a'*11, 'a'*129, ' ' + replacement, replacement + '\n', '中'*32]:
            request('admin/token', {**change, 'new':invalid}, method='PUT', status=400)
        request('admin/token', change, method='PUT', token=None, cookie=cookie, status=204)
        request('tokens', token=None, cookie=cookie, status=401)
        assert request('tokens', token=replacement) == tokens
        request('tokens', status=401)
        assert docker('exec', cid, 'cat', '/data/admin.token') == replacement
        assert docker('exec', cid, 'stat', '-c', '%a', '/data/admin.token') == '600'
        assert request('voices', token=user) == [voice]
        request('tokens/'+created['id'], method='DELETE',status=204,token=replacement)
        request('tts',data,token=user,status=401)
        usage('long input + concurrent requests')
        print(docker('exec',cid,'cat','/sys/fs/cgroup/memory.events'))
        print('PASS: native speech, streaming, WAV, cache, limits, concurrency, permissions')
    finally:
        subprocess.run(['docker','rm','-f',cid],stdout=subprocess.DEVNULL)


if __name__ == '__main__':
    test()
