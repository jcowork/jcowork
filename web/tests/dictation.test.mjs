// Run with node --test tests/dictation.test.mjs (Node 24+).
import { registerHooks } from 'node:module';
import assert from 'node:assert/strict';
import test from 'node:test';

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '../config' || specifier === './voiceClient') specifier += '.ts';
    return next(specifier, context);
  },
});
const { DictationClient } = await import('../src/utils/dictationClient.ts');

function setup(t) {
  const state = { sent: [], errors: [], finals: [], stops: 0 };
  t.after(() => state.client.close());
  const install = (name, value) => {
    const old = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { value, configurable: true });
    t.after(() => old ? Object.defineProperty(globalThis, name, old) : delete globalThis[name]);
  };
  install('window', { location: { protocol: 'http:', host: 'localhost' }, setTimeout, clearTimeout });
  install('navigator', { mediaDevices: {
    getUserMedia: async () => ({ getTracks: () => [{ stop: () => state.stops++ }] }),
  } });
  install('WebSocket', class {
    static OPEN = 1;
    readyState = 1;
    constructor() { state.socket = this; }
    send(frame) { state.sent.push(frame); }
    close() { this.readyState = 3; }
  });
  install('AudioContext', class {
    audioWorklet = { addModule: async () => {} };
    createMediaStreamSource() { return { connect() {} }; }
    createGain() { return { gain: {}, connect() {} }; }
    close() {}
  });
  install('AudioWorkletNode', class {
    constructor() { this.port = state.port = {}; }
    connect() {}
    disconnect() {}
  });
  state.client = new DictationClient('test', {
    onError: e => state.errors.push(e),
    onFinal: text => state.finals.push(text),
  });
  state.receive = (type, text) => state.socket.onmessage({ data: JSON.stringify({ type, text }) });
  return state;
}

test('a short utterance stopped during connection arrives before stop, exactly once', async t => {
  const s = setup(t);
  await s.client.start();
  s.socket.onopen();
  for (let i = 1; i <= 5; i++) s.port.onmessage({ data: new Uint8Array(1280).fill(i).buffer });
  s.client.stop();
  assert.equal(s.stops, 1);
  assert.equal(s.sent.length, 1);
  s.receive('ready');
  s.receive('ready');
  assert.equal(s.sent.length, 4);
  assert.equal(s.sent[1][0], 1);
  assert.equal(s.sent[1][5119], 4);
  assert.equal(s.sent[2][0], 5);
  assert.equal(JSON.parse(s.sent[3]).type, 'stop');
  s.receive('final', '你好');
  s.socket.onclose();
  assert.deepEqual(s.finals, ['你好']);
  assert.deepEqual(s.errors, []);
});

test('cancel during permission request releases late microphone without opening a socket', async t => {
  const s = setup(t);
  const starting = s.client.start();
  s.client.stop();
  await starting;
  assert.equal(s.stops, 1);
  assert.equal(s.socket, undefined);
});

test('unexpected disconnect releases microphone and reports one error', async t => {
  const s = setup(t);
  await s.client.start();
  s.socket.onerror();
  s.socket.onclose();
  assert.deepEqual(s.errors, ['CONNECTION_FAILED']);
  assert.equal(s.stops, 1);
});

test('48 kHz microphone worklet sends 40 ms PCM frames and receives text', async t => {
  const s = setup(t);
  const { WORKLET_CODE } = await import('../src/utils/voiceClient.ts');
  const { runInNewContext } = await import('node:vm');
  let processor;
  runInNewContext(WORKLET_CODE, {
    sampleRate: 48000,
    AudioWorkletProcessor: class {},
    registerProcessor(name, Processor) {
      assert.equal(name, 'pcm-capture');
      processor = new Processor();
    },
  });
  await s.client.start();
  s.socket.onopen();
  s.receive('ready');
  processor.port = { postMessage: data => s.port.onmessage({ data }) };
  for (let i = 0; i < 15; i++) processor.process([[new Float32Array(128).fill(0.5)]]);
  assert.equal(s.sent.length, 2);
  assert.equal(s.sent[1].byteLength, 1280);
  assert.equal(new Int16Array(s.sent[1])[0], 16383);
  s.receive('final', '测试语音输入');
  assert.deepEqual(s.finals, ['测试语音输入']);
});
