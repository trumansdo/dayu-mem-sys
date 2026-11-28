// 配置分层：base.toml 写全量参数，各后端配置只写差异，运行时覆盖最后应用
//
//   config/base.toml        —— 唯一完整配置（所有字段都有值）
//   config/onnx.toml        —— 本地 ONNX 模型（只含 embedding_* 差异）
//   config/http.toml        —— 远端 HTTP 嵌入（含密钥，不入库）
//   config/http.example.toml—— 同上，密钥替换为占位符（入库）
//   config/lms.toml         —— 本机 LM Studio 0.6B
//
// 合并按行进行：只覆盖 `key = value` 形式的行，注释与空行保留 base 的。
// 这比引入 TOML 解析器简单，也够用——测试配置是扁平结构（Config 无嵌套表）。

const fs = require('fs');
const path = require('path');
const { CONFIG_DIR } = require('./paths.cjs');

const KEY_LINE = /^(\s*)([A-Za-z_][A-Za-z0-9_]*)(\s*=\s*)(.*)$/;
const TABLE_LINE = /^\s*\[([A-Za-z_][A-Za-z0-9_.]*)\]\s*$/;

/**
 * 把文本拆成 [{line, table, key, fullKey, indent, sep, value}]
 *
 * `table` 是当前所在的表名（顶层为空串），`fullKey` 是 `table.key`。
 * `[multivec]` 和 `[lexical]` 都有 `enabled`，只靠 `key` 无法区分该覆盖哪个。
 */
function parseLines(text) {
  let table = '';
  return text.split(/\r?\n/).map((line) => {
    const t = line.match(TABLE_LINE);
    if (t) {
      table = t[1];
      return { line, table, key: null };
    }
    const m = line.match(KEY_LINE);
    if (!m) return { line, table, key: null };
    return {
      line,
      table,
      indent: m[1],
      key: m[2],
      fullKey: table ? `${table}.${m[2]}` : m[2],
      sep: m[3],
      value: m[4],
    };
  });
}

function formatValue(v) {
  if (typeof v === 'boolean') return String(v);
  if (typeof v === 'number') return Number.isInteger(v) ? String(v) : String(v);
  if (typeof v === 'string') return `"${v}"`;
  throw new Error(`配置值类型不支持：${typeof v}`);
}

/**
 * 用 overrides 覆盖 baseText 中的同名键。
 *
 * 已存在的键就地替换（保留缩进）。不存在的键插入到**正确的表**里：
 *
 * - 表内键（`multivec.gate_min_cos`）→ 插到该表最后一个键之后。
 *   不能直接追加到文件末尾再补一行 `[multivec]`——TOML 禁止重复定义表。
 * - 顶层键（`log_level`）→ 插到第一个表头之前。追加到末尾会被最后一个
 *   表的上下文吞掉，变成 `lexical.log_level`。
 * - 整个表都不存在 → 在文件末尾新建该表。
 */
function applyOverrides(baseText, overrides) {
  const pending = new Map(Object.entries(overrides).map(([k, v]) => [k, formatValue(v)]));
  const parsed = parseLines(baseText);

  const out = parsed.map((p) => {
    if (!p.fullKey || !pending.has(p.fullKey)) return p.line;
    const v = pending.get(p.fullKey);
    pending.delete(p.fullKey);
    return `${p.indent}${p.key}${p.sep}${v}`;
  });

  if (pending.size === 0) return out.join('\n');

  // 按目标表分组：顶层键单独放
  const byTable = new Map();
  for (const [k, v] of pending) {
    const dot = k.lastIndexOf('.');
    const table = dot > 0 ? k.slice(0, dot) : '';
    const key = dot > 0 ? k.slice(dot + 1) : k;
    if (!byTable.has(table)) byTable.set(table, []);
    byTable.get(table).push(`${key} = ${v}`);
  }

  // 从后往前插，避免下标失效
  const inserts = [];
  for (const [table, lines] of byTable) {
    if (table === '') {
      const firstTable = parsed.findIndex((p) => p.key === null && p.table !== '' && /^\s*\[/.test(p.line));
      const at = firstTable < 0 ? out.length : firstTable;
      inserts.push({ at, lines });
      continue;
    }
    const lastKey = parsed.reduce(
      (acc, p, i) => (p.table === table && p.key ? i : acc),
      -1,
    );
    if (lastKey >= 0) {
      inserts.push({ at: lastKey + 1, lines });
    } else {
      inserts.push({ at: out.length, lines: ['', `[${table}]`, ...lines] });
    }
  }

  inserts.sort((a, b) => b.at - a.at);
  for (const { at, lines } of inserts) {
    out.splice(at, 0, ...lines);
  }
  return out.join('\n');
}

function readConfigFile(name) {
  const p = path.join(CONFIG_DIR, `${name}.toml`);
  if (!fs.existsSync(p)) {
    throw new Error(`配置不存在：${p}
可用配置：${listConfigs().join(', ')}`);
  }
  return fs.readFileSync(p, 'utf8');
}

function listConfigs() {
  if (!fs.existsSync(CONFIG_DIR)) return [];
  return fs
    .readdirSync(CONFIG_DIR)
    .filter((f) => f.endsWith('.toml') && !f.endsWith('.example.toml') && f !== 'base.toml')
    .map((f) => path.basename(f, '.toml'))
    .sort();
}

/**
 * 加载配置：base.toml ← config/<name>.toml ← overrides
 *
 * @param {string} name      后端配置名（onnx / http / lms / gguf）
 * @param {object} overrides 运行时覆盖（db_path / log_dir / 参数）
 * @returns {string} 可直接交给 api.init 的 TOML 文本
 */
function load(name, overrides = {}) {
  const base = readConfigFile('base');
  const overlay = name === 'base' ? '' : readConfigFile(name);
  const merged = applyOverrides(base, keyValues(overlay));
  return applyOverrides(merged, overrides);
}

/** 提取一个配置文件里的 key = value（用于分层覆盖）
 *
 * 用 `fullKey`（带表前缀）：`gguf.toml` 里只写顶层键，所以 fullKey === key；
 * 但如果 overlay 里写了 `[multivec]` 表，也能正确覆盖到 base 的同名表。
 */
function keyValues(text) {
  const obj = {};
  for (const p of parseLines(text)) {
    if (!p.fullKey) continue;
    obj[p.fullKey] = parseRaw(p.value);
  }
  return obj;
}

function parseRaw(raw) {
  const v = raw.replace(/\s+#.*$/, '').trim();
  if (v === 'true') return true;
  if (v === 'false') return false;
  if (/^-?\d+$/.test(v)) return parseInt(v, 10);
  if (/^-?\d*\.\d+$/.test(v)) return parseFloat(v);
  const s = v.match(/^"(.*)"$/);
  return s ? s[1] : v;
}

module.exports = { load, keyValues, applyOverrides, listConfigs, parseRaw };
