import test from 'node:test';
import assert from 'node:assert/strict';
import { documentImageUrl } from '../src/components/documentImage.ts';

test('resolve Markdown images relative to the source document', () => {
  const url = documentImageUrl('数学/讲义/浓度问题.md', './media/图%201.png?v=3');
  assert.equal(decodeURIComponent(url), '/api/workspace/download?path=数学/讲义/media/图 1.png');
  assert.equal(documentImageUrl('a/b.md', '../diagram.png'), '/api/workspace/download?path=diagram.png');
  assert.equal(documentImageUrl('a/b.md', '/diagram.png'), '/api/workspace/download?path=diagram.png');
  assert.equal(documentImageUrl('a/b.md', '../%2E%2E/private.png'), undefined);
});

test('public article images use the author’s public endpoint', () => {
  assert.equal(documentImageUrl('a.md', 'media/a.gif', 'owner'),
    '/api/public-users/owner/documents/download?path=media%2Fa.gif');
});
