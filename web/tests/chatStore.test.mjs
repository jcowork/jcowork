import test from 'node:test';
import assert from 'node:assert/strict';
import { expiredHistory, createConversation, loadConversations, setActiveConvId, updateConvMessages } from '../src/chatStore.ts';

const entries = Array.from({ length: 34 }, (_, i) => ({
  id: String(i), createdAt: i, lastInputAt: i, messages: [{ role: 'user', timestamp: i, content: String(i) }],
}));

test('keep 30 histories per account in addition to the open conversation, ignoring blank drafts', () => {
  const rows = [...entries, { id: 'blank', messages: [] }];
  assert.deepEqual(expiredHistory(rows, '0', new Set()).map(c => c.id), ['3','2','1']);
  assert.equal(expiredHistory(entries.slice(0, 30), 'blank', new Set()).length, 0);
});

test('reopening, replying and ongoing generation protect old conversations', () => {
  const rows = entries.map(c => ({...c}));
  rows[1].lastActiveAt = 500;
  rows[2].messages = [{role: 'assistant', timestamp: 550}];
  assert.deepEqual(expiredHistory(rows,'0',new Set(['3'])).map(c => c.id), ['6','5','4']);
});

test('adding a conversation retains old turns and never trims another account', () => {
  const map = new Map();
  globalThis.localStorage = { getItem: k => map.get(k) ?? null, setItem: (k,v) => map.set(k,v) };
  for (const user of ['one','two']) {
    setActiveConvId(user,'0');
    for (const row of entries.slice(0,31)) updateConvMessages(user,row.id,row.messages);
    assert.equal(loadConversations(user).length,31);
  }
  const newId = createConversation();
  setActiveConvId('one',newId);
  assert.equal(loadConversations('one').length,30);
  assert.equal(loadConversations('two').length,31);
  const previous = loadConversations('one')[0];
  updateConvMessages('one',newId,[{role:'user',timestamp:100,content:'new'}]);
  assert.deepEqual(loadConversations('one').find(c=>c.id===previous.id),previous);
});
