import assert from 'node:assert/strict';
import test from 'node:test';
import { beginReply, resumeReply, updateReply, contextMessages } from '../src/utils/chatTurn.ts';

const user = { role: 'user', timestamp: 1, content: 'question' };
const run = (...events) => events.reduce(updateReply, [user, beginReply(1)]);

test('one reply across tools, intermediate text and a background notice', () => {
  const notice = { role: 'assistant', kind: 'task_result', content: 'notice' };
  const messages = run(
    { type: 'status', content: 'working' },
    { type: 'delta', content: 'checking' },
    { type: 'start', name: 'read', content: 'args' },
    { type: 'end', name: 'read', content: 'result' },
    { type: 'delta', content: 'final' },
  );
  assert.equal(messages[1].streaming, true);
  const finished = updateReply(updateReply([...messages, notice],
    { type: 'delta', content: ' answer' }), { type: 'done' });
  assert.deepEqual(finished.map(m => m.content), ['question', 'final answer', 'notice']);
  assert.deepEqual(finished[1].events.map(e => e.content), ['working', 'checking', 'args', 'result']);
  assert.equal(finished[1].streaming, false);
  assert.equal(updateReply(finished, { type: 'interrupted' }), finished);
});

test('interruptions keep partial text inside the disclosure and allow fallback', () => {
  const messages = run({ type: 'delta', content: 'partial' }, { type: 'interrupted' });
  assert.equal(messages[1].content, '');
  assert.equal(messages[1].events.at(-1).content, 'partial');
  const resumed = updateReply(messages, { type: 'delta', content: 'fallback' });
  assert.equal(updateReply(resumed, { type: 'done' })[1].content, 'fallback');
});

test('reloaded model history includes converted images and the answer only', () => {
  const messages = run({ type: 'image', content: 'html' }, { type: 'status', content: 'reading' },
    { type: 'delta', content: 'reply' }, { type: 'done' });
  const history = contextMessages(JSON.parse(JSON.stringify(messages)));
  assert.deepEqual(history.map(m => m.content), ['question', 'html', 'reply']);
  assert.equal(history[1].kind, 'image_html');
});

test('replay replaces partial events while preserving images and task notices', () => {
  const notice = { role: 'assistant', kind: 'task_result', content: 'notice' };
  const messages = run({ type: 'image', content: 'html' }, { type: 'status', content: 'first' },
    { type: 'delta', content: 'partial' }, { type: 'interrupted' });
  const replay = resumeReply([...messages, notice], 2);
  assert.deepEqual(replay, [user, { ...beginReply(2), events: [{ type: 'image', content: 'html' }] }, notice]);
});

test('disconnect snapshots remain visible but allow replay without duplicating the answer', async () => {
  const { snapshotMessages } = await import('../src/utils/chatTurn.ts');
  const partial = snapshotMessages(run({ type: 'delta', content: 'partial' }));
  assert.equal(partial[1].content, 'partial');
  assert.equal(partial[1].streaming, false);
  assert.deepEqual(contextMessages(partial), [user]);
  const replay = resumeReply(partial, 2);
  const done = updateReply(updateReply(replay, { type: 'delta', content: 'complete' }), { type: 'done' });
  assert.deepEqual(contextMessages(done).map(m => m.content), ['question', 'complete']);
  assert.equal(resumeReply(done, 3), done);
});
