#!/usr/bin/env python3
"""Exercise the installed Android APK through its real debug WebView buttons.

Requires adb and Node >=22 (native WebSocket). No emulator microphone input or
network service is needed: silent PCM still proves that capture actually runs.
"""
import argparse
import array
import io
import json
import math
import pathlib
import re
import subprocess
import time
import urllib.request
import uuid
import wave

CDP = r"""
const [url, expression] = process.argv.slice(1);
const socket = new WebSocket(url);
let completed = false;
const timeout = setTimeout(() => { console.error('CDP response timeout'); process.exit(1); }, 20000);
socket.addEventListener('error', () => { if (!completed) { console.error('CDP connection failed'); process.exit(1); } });
socket.addEventListener('open', () => socket.send(JSON.stringify({id:1,method:'Runtime.evaluate',params:{expression,awaitPromise:true,returnByValue:true}})));
socket.addEventListener('message', ({data}) => {
  const message = JSON.parse(data);
  if (message.id !== 1) return;
  clearTimeout(timeout);
  completed = true;
  if (message.error || message.result.exceptionDetails) {console.error(JSON.stringify(message));process.exit(1);}
  console.log(JSON.stringify(message.result.result.value ?? null)); socket.close();
});
"""

# Tauri's invoke cannot be wrapped (a non-writable property), so record what
# the page showed instead: every change of the recorder/home controls, notices
# (they fade after a few seconds) and each click, with page timestamps. A run
# that times out then shows whether the tap started anything at all.
TRACE = r"""
(() => {
  if (!window.__TAURI_INTERNALS__) return false;
  if (window.__smokeTrace) return true;
  const log = window.__smokeTrace = [];
  const push = entry => { log.push({at: Math.round(performance.now()), ...entry}); if (log.length > 600) log.shift(); };
  const view = () => {
    const button = id => { const element = document.querySelector(id); return element ? (element.disabled ? 'disabled' : 'enabled') : '-'; };
    return {
      quick: button('#quick-record'), stop: button('#stop-recording'), pause: button('#pause-recording'),
      boot: !!document.querySelector('.boot'), dialog: !!document.querySelector('dialog[open]'),
      notice: document.querySelector('#status')?.innerText?.trim() || '',
    };
  };
  let last = '';
  new MutationObserver(() => {
    const state = view(), key = JSON.stringify(state);
    if (key !== last) { last = key; push(state); }
  }).observe(document.documentElement, {subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ['disabled']});
  document.addEventListener('click', event => push({click: event.target?.closest?.('[id]')?.id || event.target?.tagName || '?'}), true);
  push(view());
  return true;
})()
"""

class Smoke:
    def __init__(self, args):
        self.args = args
        self.output = pathlib.Path(args.output)
        self.output.mkdir(parents=True, exist_ok=True)
        self.socket = None
        self.forward = None
        self.snapshots = []
        self.pcm_readiness = []
        self.events = []
        self.traces = []

    def adb(self, *command, binary=False, check=True, timeout=30):
        serial = ['-s', self.args.serial] if self.args.serial else []
        result = subprocess.run(['adb', *serial, *command], capture_output=True, timeout=timeout)
        if check and result.returncode:
            raise RuntimeError(f'adb {command}: {result.stderr.decode(errors="replace")}')
        return result.stdout if binary else result.stdout.decode(errors='replace').strip()

    def foreground(self):
        activities = self.adb('shell', 'dumpsys', 'activity', 'activities')
        top = '\n'.join(line for line in activities.splitlines() if 'topResumedActivity' in line)
        if self.args.package not in top:
            raise RuntimeError(f'Application lost foreground: {top}')
        crashes = self.adb('logcat', '-d', '-b', 'crash')
        if self.args.package in crashes and ('FATAL EXCEPTION' in crashes or 'Fatal signal' in crashes):
            raise RuntimeError('Application crash detected; see logcat-crash.txt')

    def connect(self):
        pid = self.adb('shell', 'pidof', self.args.package).split()[0]
        sockets = self.adb('shell', 'cat', '/proc/net/unix')
        candidates = re.findall(r'@([^\s]*webview_devtools_remote[^\s]*)', sockets)
        candidates.sort(key=lambda name: pid not in name)
        for name in candidates:
            port = self.adb('forward', 'tcp:0', f'localabstract:{name}')
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{port}/json', timeout=3) as response:
                    targets = json.load(response)
                for target in targets:
                    if target.get('type') == 'page' and target.get('webSocketDebuggerUrl'):
                        self.socket = target['webSocketDebuggerUrl']
                        self.forward = port
                        return True
            except (OSError, ValueError):
                pass
            self.adb('forward', '--remove', f'tcp:{port}', check=False)
        return False

    def evaluate(self, expression):
        result = subprocess.run(['node', '--input-type=module', '-e', CDP, self.socket, expression], capture_output=True, text=True, timeout=25)
        if result.returncode:
            raise RuntimeError(f'CDP: {result.stderr}')
        return json.loads(result.stdout)

    def click(self, selector):
        # Check and click in one evaluation: a button can be disabled between
        # two CDP round trips, and click() on a disabled button is a silent no-op.
        expression = f'(() => {{ const button = document.querySelector({json.dumps(selector)}); if (!button || button.disabled) return false; button.click(); return true; }})()'
        self.wait(lambda: self.evaluate(expression), f'enabled button {selector}')

    def wait(self, predicate, label, timeout=35, check_foreground=True):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            try:
                if check_foreground:
                    self.foreground()
                value = predicate()
                if value:
                    return value
            except (RuntimeError, OSError, IndexError) as error:
                last = str(error)
                # A crash is not a transient CDP or loading error.
                if 'lost foreground' in last or 'crash detected' in last:
                    raise
            time.sleep(0.3)
        raise RuntimeError(f'Timed out waiting for {label}: {last}')

    def collect_trace(self, label):
        try:
            trace = self.evaluate('({now: Math.round(performance.now()), changes: window.__smokeTrace || []})')
        except (RuntimeError, OSError, ValueError, subprocess.TimeoutExpired) as error:
            trace = {'error': str(error)}
        self.traces.append({'label': label, **trace})

    def invoke(self, name):
        return self.evaluate(f'window.__TAURI_INTERNALS__.invoke({json.dumps(name)})')

    def status(self):
        status = self.invoke('recording_activity_snapshot')
        self.snapshots.append(status)
        return status

    def state(self, state):
        status = self.status()
        return status if status.get('state') == state else None

    def history_entry(self, identifier):
        return next((entry for entry in self.invoke('list_history') if entry['id'] == identifier), None)

    def native_journal(self, source):
        return json.loads(self.adb('exec-out', 'run-as', self.args.package, 'cat', source + '.state.json'))

    def event(self, action, status=None):
        self.events.append({'action': action, 'monotonicSeconds': time.monotonic(), 'status': status})

    def reconnect(self):
        old_forward = self.forward
        self.wait(self.connect, 'debug WebView after foreground return', timeout=30)
        if old_forward and old_forward != self.forward:
            self.adb('forward', '--remove', f'tcp:{old_forward}', check=False)
        self.wait(lambda: self.evaluate(TRACE), 'Tauri bridge after foreground return')

    def background_capture(self, source):
        for mode in ['screen-off', 'home']:
            baseline = self.native_journal(source)
            self.event(mode + '-begin', baseline)
            if mode == 'screen-off':
                self.adb('shell', 'input', 'keyevent', '223')  # KEYCODE_SLEEP
            else:
                self.adb('shell', 'input', 'keyevent', '3')  # KEYCODE_HOME
            time.sleep(2)
            def advanced():
                status = self.native_journal(source)
                assert status['path'] == source and status['state'] == 'recording', status
                return status if status.get('elapsedMillis', 0) > baseline.get('elapsedMillis', 0) else None
            # Foreground is intentionally absent here; read the service journal
            # directly, without calling the WebView or any Tauri command.
            status = self.wait(advanced, mode + ' native capture progress', timeout=12, check_foreground=False)
            self.event(mode + '-progress', status)
            if mode == 'screen-off':
                self.adb('shell', 'input', 'keyevent', '224')  # KEYCODE_WAKEUP
                self.adb('shell', 'input', 'keyevent', '82')  # unlock emulator
            else:
                self.adb('shell', 'am', 'start', '-W', '-f', '0x24000000', '-n', self.args.package + '/.MainActivity')
            def foreground_restored():
                try:
                    self.foreground()
                    return True
                except RuntimeError as error:
                    if 'crash detected' in str(error):
                        raise
                    return False
            self.wait(foreground_restored, 'foreground restored', timeout=15, check_foreground=False)
            self.reconnect()
            restored = self.wait(lambda: self.state('recording'), 'same recording restored')
            assert restored['path'] == source, 'Background return replaced the recording session'
            self.event(mode + '-foreground-restored', restored)

    def recording(self, pause=False):
        # The home screen's record button starts a capture from the record list.
        self.click('#quick-record')
        status = self.wait(lambda: self.state('recording'), 'native recording state')
        source = status['path']
        self.wait(lambda: self.state('recording') and self.status().get('elapsedMillis', 0) >= 1500, 'measured PCM duration')
        def measured_journal():
            journal = self.adb('exec-out', 'run-as', self.args.package, 'cat', source + '.state.json')
            native = json.loads(journal)
            return native if native.get('elapsedMillis', 0) > 0 else None
        native = self.wait(measured_journal, 'measured native journal')
        assert native['path'] == source and native['state'] == 'recording', native
        assert native.get('elapsedMillis', 0) > 0, native
        def flushed_pcm():
            audio = self.adb('exec-out', 'run-as', self.args.package, 'cat', source, binary=True)
            observation = {'path': source, 'bytes': len(audio), 'headerHex': audio[:44].hex(), 'elapsedMillis': native.get('elapsedMillis')}
            self.pcm_readiness.append(observation)
            # Native capture time counts accepted samples. Buffered WAV output
            # can still contain only its header until a later disk flush.
            return observation if len(audio) > 44 and audio[:4] == b'RIFF' and audio[8:12] == b'WAVE' else None
        pcm = self.wait(flushed_pcm, 'flushed RIFF/WAVE PCM bytes', timeout=35)
        print(f'Captured PCM readiness: {json.dumps(pcm)}')
        if pause:
            self.background_capture(source)
        if pause:
            self.click('#pause-recording')
            self.wait(lambda: self.state('paused'), 'native pause')
            # A PCM read already accepted before pause may finish writing once.
            time.sleep(0.25)
            baseline = self.state('paused')['elapsedMillis']
            time.sleep(1.2)
            paused = self.state('paused')
            assert paused and paused['elapsedMillis'] == baseline, 'Capture clock advanced during pause'
            self.click('#pause-recording')
            self.wait(lambda: self.state('recording') and self.status()['elapsedMillis'] > baseline + 500, 'native resume')
        self.click('#stop-recording')
        identifier = 'hearing-recording-' + pathlib.Path(source).stem.removeprefix('hearfolio-recording-')
        if pause:
            # Leave immediately after Stop. Do not poll the WebView: saving must
            # reach the durable archive without a second foreground IPC call.
            self.adb('shell', 'input', 'keyevent', '3')
            history = str(pathlib.Path(source).parent.parent / 'history.json')
            def committed():
                raw = self.adb('exec-out', 'run-as', self.args.package, 'cat', history, check=False)
                return identifier in raw
            self.wait(committed, 'archive commit with activity hidden', timeout=60, check_foreground=False)
            self.adb('shell', 'am', 'start', '-W', '-f', '0x24000000', '-n', self.args.package + '/.MainActivity')
            self.reconnect()
        self.wait(lambda: self.evaluate('!!document.querySelector("#quick-record:enabled")'), 'recorder unlocked')
        entry = self.wait(lambda: self.history_entry(identifier), 'durable archived recording', timeout=60)
        self.wait(lambda: self.evaluate(f"!!document.querySelector('[data-history={identifier}]')"), 'saved recording row')
        assert len([item for item in self.invoke('list_history') if item['id'] == identifier]) == 1
        audio = self.adb('exec-out', 'run-as', self.args.package, 'cat', entry['inputPath'], binary=True)
        # Finished recordings are compacted to AAC in MP4; the WAV is kept only when compaction fails.
        if entry['inputPath'].endswith('.m4a'):
            assert len(audio) > 1024 and audio[4:8] == b'ftyp', 'Invalid compacted AAC recording'
            extension = 'm4a'
        else:
            with wave.open(io.BytesIO(audio)) as wav:
                assert wav.getnchannels() == 1 and wav.getsampwidth() == 2 and wav.getnframes() > 0, 'Invalid recorded PCM WAV'
            extension = 'wav'
        self.event('archived-audio', {'path': entry['inputPath'], 'bytes': len(audio)})
        (self.output / f'{identifier}.{extension}').write_bytes(audio)
        self.foreground()
        return identifier

    def recovery(self):
        """Interrupt a long save, then capture again while it is being recovered."""
        assert self.adb('shell', 'getprop', 'ro.kernel.qemu') == '1', 'Requires an emulator'
        package = self.args.package
        stamp = str(time.time_ns())
        first = 'hearing-recording-' + stamp
        stem = 'archive/temp/hearfolio-recording-' + stamp

        def write(suffix, content):
            serial = ['-s', self.args.serial] if self.args.serial else []
            subprocess.run(['adb', *serial, 'shell', '-T', 'run-as', package, 'sh', '-c',
                            f"'cat > {stem}{suffix}'"], input=content, check=True, timeout=60)

        def launch():
            self.adb('shell', 'am', 'start', '-W', '-n', package + '/.MainActivity')
            self.reconnect()

        def pending():
            return self.invoke('recording_saves')['pending']

        self.adb('shell', 'am', 'force-stop', package)
        audio = io.BytesIO()
        with wave.open(audio, 'wb') as wav:
            wav.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
            tone = array.array('h', (int(1800 * math.sin(2 * math.pi * 220 * i / 16000)) for i in range(16000)))
            wav.writeframes(tone.tobytes() * 1200)
        write('.wav', audio.getvalue())
        write('.save.json', json.dumps({
            'name': 'Recovery.wav', 'created_at': int(time.time() * 1000), 'client_id': str(uuid.uuid4()),
            'configuration': {'provider': 'openrouter', 'model': 'google/gemini-2.5-flash', 'mode': 'streaming'},
            'warning': None, 'destination': None,
        }).encode())
        launch()
        assert first in pending()
        self.adb('shell', 'am', 'force-stop', package)
        launch()
        self.wait(lambda: self.evaluate('document.querySelectorAll(".save-status").length === 1'), 'one save status')
        self.click('#quick-record')
        session = self.wait(lambda: self.state('recording'), 'capture during recovery')
        assert first in pending()
        second = 'hearing-recording-' + pathlib.Path(session['path']).stem.removeprefix('hearfolio-recording-')
        self.wait(lambda: self.status().get('elapsedMillis', 0) > 1700, 'new PCM samples')
        self.click('#stop-recording')
        self.wait(lambda: self.evaluate('!!document.querySelector("#quick-record:enabled")'), 'recorder unlocked')
        self.adb('shell', 'input', 'keyevent', '3')

        def both_committed():
            raw = self.adb('exec-out', 'run-as', package, 'cat', 'archive/history.json', check=False)
            return first in raw and second in raw

        self.wait(both_committed, 'both archive commits', timeout=140, check_foreground=False)
        launch()
        for identifier, minimum in [(first, 1199), (second, 1)]:
            entries = [item for item in self.invoke('list_history') if item['id'] == identifier]
            assert len(entries) == 1 and entries[0]['durationSeconds'] >= minimum, entries
        assert not pending() and not self.invoke('list_loose_recordings')
        self.collect_trace('after-recovery')
        assert not [item for item in self.traces[-1]['changes'] if item.get('notice')]
        print('PASS: interrupted 20-minute save, simultaneous capture, two unique background saves, no notices')

    def run(self):
        if self.args.recovery and self.adb('shell', 'getprop', 'ro.kernel.qemu') != '1':
            raise RuntimeError('Recovery fixture requires an emulator')
        # A newly booted hosted emulator can spend longer optimizing the APK.
        # Keep the UI/capture deadlines unchanged; allow extra install time only.
        self.adb('install', '-r', self.args.apk, timeout=120)
        self.adb('shell', 'pm', 'clear', self.args.package)
        for permission in ['android.permission.RECORD_AUDIO', 'android.permission.POST_NOTIFICATIONS']:
            self.adb('shell', 'pm', 'grant', self.args.package, permission)
        self.adb('logcat', '-c')
        self.adb('shell', 'am', 'start', '-W', '-n', self.args.package + '/.MainActivity')
        self.wait(self.connect, 'debug WebView CDP', timeout=60)
        self.wait(lambda: self.evaluate(TRACE), 'Tauri bridge')
        first = self.recording(pause=True)
        second = self.recording()
        assert first != second, 'Second capture reused the previous session'
        print('PASS: real UI start/screen-off/home/pause/resume/stop/restart; native journal, PCM WAV, foreground and crash checks')
        if self.args.recovery:
            self.recovery()

    def diagnostics(self):
        if self.socket:
            self.collect_trace('final')
        (self.output / 'ui-trace.json').write_text(json.dumps(self.traces, indent=2))
        for buffer in ['main', 'crash']:
            (self.output / f'logcat-{buffer}.txt').write_text(self.adb('logcat', '-d', '-b', buffer, check=False))
        (self.output / 'activity.txt').write_text(self.adb('shell', 'dumpsys', 'activity', 'activities', check=False))
        (self.output / 'snapshots.json').write_text(json.dumps(self.snapshots, indent=2))
        (self.output / 'pcm-readiness.json').write_text(json.dumps(self.pcm_readiness, indent=2))
        (self.output / 'events.json').write_text(json.dumps(self.events, indent=2))
        (self.output / 'screen.png').write_bytes(self.adb('exec-out', 'screencap', '-p', binary=True, check=False))
        if self.forward:
            self.adb('forward', '--remove', f'tcp:{self.forward}', check=False)

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apk', required=True)
    parser.add_argument('--serial')
    parser.add_argument('--recovery', action='store_true', help='Also interrupt and resume a long save (emulator only)')
    parser.add_argument('--package', default='com.bubaley.speechdesk')
    parser.add_argument('--output', default='android-runtime-results')
    args = parser.parse_args()
    if not pathlib.Path(args.apk).is_file():
        parser.error(f'APK must be an existing file: {args.apk!r}')
    smoke = Smoke(args)
    try:
        smoke.run()
    finally:
        smoke.diagnostics()
