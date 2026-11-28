// 配置分层的回归测试。
//
// 锁的是「同名键必须按表区分」这一条：`[multivec]` 和 `[lexical]` 都有
// `enabled`，早期实现按裸 key 匹配，`--set "multivec.enabled=false"` 会
// 覆盖到第一个出现的 `enabled`（可能是 lexical 的），导致消融实验跑错组。
//
// 运行：node --test test/code/lib/config.test.cjs

const test = require('node:test');
const assert = require('node:assert/strict');

const { applyOverrides, keyValues, parseRaw } = require('./config.cjs');

const BASE = [
  '[multivec]',
  'enabled = true',
  'beta = 0.2',
  '',
  '[lexical]',
  'enabled = false',
  'beta = 0.3',
  '',
].join('\n');

/** 取出某个表里的所有 key = value 行，方便断言 */
function section(toml, name) {
  const lines = toml.split('\n');
  const start = lines.findIndex((l) => l.trim() === `[${name}]`);
  if (start < 0) return {};
  const out = {};
  for (let i = start + 1; i < lines.length; i++) {
    if (/^\s*\[/.test(lines[i])) break;
    const m = lines[i].match(/^(\w+)\s*=\s*(.+)$/);
    if (m) out[m[1]] = parseRaw(m[2]);
  }
  return out;
}

test('parseLines 给每个键带表前缀', () => {
  const kv = keyValues(BASE);
  assert.equal(kv['multivec.enabled'], true);
  assert.equal(kv['lexical.enabled'], false);
  assert.equal(kv['multivec.beta'], 0.2);
  assert.equal(kv['lexical.beta'], 0.3);
});

test('同名键按表覆盖，互不影响', () => {
  const out = applyOverrides(BASE, { 'multivec.enabled': false });
  assert.deepEqual(section(out, 'multivec'), { enabled: false, beta: 0.2 });
  assert.deepEqual(section(out, 'lexical'), { enabled: false, beta: 0.3 });
});

test('只覆盖 lexical 时 multivec 保持原值', () => {
  const out = applyOverrides(BASE, { 'lexical.enabled': true });
  assert.deepEqual(section(out, 'multivec'), { enabled: true, beta: 0.2 });
  assert.deepEqual(section(out, 'lexical'), { enabled: true, beta: 0.3 });
});

test('同时覆盖两个表的同名键', () => {
  const out = applyOverrides(BASE, {
    'multivec.enabled': false,
    'lexical.enabled': true,
  });
  assert.equal(section(out, 'multivec').enabled, false);
  assert.equal(section(out, 'lexical').enabled, true);
});

test('base 未声明的键追加时拆成表 + 键', () => {
  const out = applyOverrides(BASE, { 'multivec.gate_min_cos': 0.35 });
  // 不能写成 `multivec.gate_min_cos = 0.35`——TOML 会把它当成一个带点的
  // 顶层键，服务端读 `[multivec]` 表时看不到。
  assert.ok(!out.includes('multivec.gate_min_cos ='));
  assert.deepEqual(section(out, 'multivec'), {
    enabled: true,
    beta: 0.2,
    gate_min_cos: 0.35,
  });
});

test('未声明的顶层键原样追加', () => {
  const out = applyOverrides(BASE, { log_level: 'debug' });
  // 字符串值带引号，且必须落在第一个表头之前——追加到末尾会被
  // 最后一个表的上下文吞掉，变成 `lexical.log_level`。
  assert.ok(out.includes('log_level = "debug"'));
  assert.ok(out.indexOf('log_level') < out.indexOf('[multivec]'));
});

test('重复覆盖同一键只生效一次', () => {
  const out = applyOverrides(BASE, { 'lexical.beta': 0.5 });
  const hits = out.split('\n').filter((l) => l.trim() === 'beta = 0.5');
  assert.equal(hits.length, 1);
});

test('parseRaw 处理布尔/整数/浮点/字符串', () => {
  assert.equal(parseRaw('true'), true);
  assert.equal(parseRaw('false'), false);
  assert.equal(parseRaw('42'), 42);
  assert.equal(parseRaw('0.25'), 0.25);
  assert.equal(parseRaw('gguf'), 'gguf');
});

test('行内注释被剥离', () => {
  assert.equal(parseRaw('0.3  # 实测值'), 0.3);
  assert.equal(parseRaw('true # 默认开'), true);
});
