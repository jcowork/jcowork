import test from 'node:test';
import assert from 'node:assert/strict';
import { titleFromMessages, nameHistoryChat, deleteConversation, expiredHistory, createConversation, loadConversations, setActiveConvId, updateConvMessages } from '../src/chatStore.ts';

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

test('short history phrases skip greetings and keep the actual subject', () => {
  const title = (...texts) => titleFromMessages(texts.map(content => ({role: 'user', content})));
  assert.equal(title('你好', '你帮我看下今天北京有什么重要活动'), '今天北京重要活动');
  assert.equal(title('PDF文件上传时失败，你看看怎么解决下'), 'PDF文件上传时失败');
  assert.equal(title('麻烦帮我出一份初一上学期英语摸底试卷'), '初一上学期英语摸底试卷');
  assert.equal(title('好的', '请帮我查一下飞书群成员', '确认'), '飞书群成员');
});

test('a late title preserves new turns and activity, remains stable and cannot revive a deleted chat', async t => {
  const msg = { role: 'user', timestamp: 20, content: 'PDF文件上传时失败' };
  const answer = { role: 'assistant', timestamp: 21, content: '回复内容' };
  const pending = [];
  const requests = t.mock.method(globalThis, 'fetch', async (_, options) => {
    assert.deepEqual(JSON.parse(options.body), [msg.content]);
    return new Promise(resolve => pending.push(() => resolve(Response.json({title:'PDF 上传排查'}))));
  });
  for (const id of ['stable','deleted']) {
    updateConvMessages('test',id,[msg,answer]);
    const naming = nameHistoryChat('test', id, 'fake');
    await nameHistoryChat('test', id, 'fake');
    updateConvMessages('test',id,[msg,answer,answer]);
    const find = () => loadConversations('test').find(c => c.id === id);
    const before = find();
    if (id === 'deleted') deleteConversation('test',id);
    pending.shift()();
    await naming;
    if (id === 'deleted') assert.equal(find(), undefined);
    else {
      assert.equal(find().lastActiveAt,before.lastActiveAt);
      assert.deepEqual(find().messages,before.messages);
      updateConvMessages('test',id,[msg,answer,answer,msg]);
      assert.equal(find().title,'PDF 上传排查');
      await nameHistoryChat('test', id, 'fake');
    }
  }
  assert.equal(requests.mock.callCount(),2);
});
