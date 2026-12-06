// Regression: the host validator must accept every structure the component
// registry documents (option-list fields / option action payloads) while still
// rejecting resource bombs. Run: node scripts/test_genui_validation.mjs
import assert from 'node:assert/strict';
import { validateDesc } from '../web/src/utils/genUi.ts';

const envelope = (root) => ({ version: 1, id: 't', title: 'T', speech: 's', root });
const ok = (root) => assert.equal(validateDesc(envelope(root)).ok, true,
  JSON.stringify(validateDesc(envelope(root))));
const bad = (root, reasonPart) => {
  const v = validateDesc(envelope(root));
  assert.equal(v.ok, false);
  if (reasonPart) assert.ok(v.reason.includes(reasonPart), v.reason);
};

// 1. option-list.fields[].label — string at prop depth 5 (was wrongly rejected).
ok({ component: 'option-list', props: { mode: 'single', bind: 'choice', options: [
  { id: 'a', title: 'A', tags: ['x'], fields: [{ label: '人均', value: '¥680' }] },
] } });

// 2. option.action.payload.k.v — depth 6, the deepest legitimate registry path.
ok({ component: 'option-list', props: { mode: 'none', options: [
  { id: 'a', title: 'A', action: { id: 'go', label: '去', payload: { nest: { k: 1 } } } },
] } });

// 3. confirm-bar summary list + nested payload still fine.
ok({ component: 'confirm-bar', props: {
  summary: [{ label: '已选', value: 'A' }],
  confirm: { id: 'book', label: '订', confirm: '确认？', payload: { a: { b: 2 } } },
} });

// 4. Depth bomb beyond the guard must still degrade.
let bomb = { component: 'text', props: { text: 'x' } };
for (let i = 0; i < 9; i++) bomb = { component: 'stack', props: { deep: bomb } };
bad(bomb, '资源上限');

// 5. Unknown component / oversize string still degrade.
bad({ component: 'script', props: {} }, '注册表');
bad({ component: 'text', props: { text: 'x'.repeat(2001) } }, '资源上限');

// 6. Payload byte cap still enforced on option actions.
bad({ component: 'option-list', props: { mode: 'none', options: [
  { id: 'a', title: 'A', action: { id: 'go', label: '去', payload: { s: 'x'.repeat(2000) } } },
] } });

console.log('genui validation regression: 6/6 PASS');