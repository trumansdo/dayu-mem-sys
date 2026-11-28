// 极简 TOML 解析器：只支持场景声明需要的子集
//
// 为什么不用现成的库：场景文件是受控格式（我们写的），依赖一棵 TOML 解析树
// 换不来任何东西。这里的实现只覆盖 5 种值（字符串 / 整数 / 浮点 / 布尔 / 数组），
// 遇到不支持的结构直接抛错，而不是静默忽略——静默忽略会让拼错的字段名
// 变成「参数没生效但没人知道」。
//
// 支持：
//   [table]        表
//   [table.sub]    子表（展平成 'table.sub'）
//   key = "str"    字符串（支持 \" 与 \\ 转义）
//   key = 42       整数
//   key = 1.5      浮点
//   key = true     布尔
//   key = [1, 2]   同类型数组
//   # 注释         行内与整行
//
// 不支持（遇到即报错）：多行字符串、日期时间、内联表、数组表 [[x]]。

const TABLE = /^\s*\[([A-Za-z0-9_.-]+)\]\s*(?:#.*)?$/;
const KEY = /^\s*([A-Za-z0-9_-]+)\s*=\s*(.*)$/;

/** 去掉行尾注释，但保留字符串内部的 # */
function stripComment(raw) {
  let inStr = false;
  let escaped = false;
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (c === '\\' && inStr) {
      escaped = true;
      continue;
    }
    if (c === '"') {
      inStr = !inStr;
      continue;
    }
    if (c === '#' && !inStr) return raw.slice(0, i);
  }
  return raw;
}

function parseString(raw, where) {
  const m = raw.match(/^"((?:[^"\\]|\\.)*)"$/);
  if (!m) throw new Error(`${where}：字符串必须以双引号闭合，得到 ${raw}`);
  return m[1].replace(/\\(["\\])/g, '$1');
}

/** 按引号感知的逗号切分数组元素：`["a,b", 1]` → ['"a,b"', '1'] */
function splitArray(inner) {
  const parts = [];
  let cur = '';
  let inStr = false;
  let escaped = false;
  for (const c of inner) {
    if (escaped) {
      cur += c;
      escaped = false;
      continue;
    }
    if (c === '\\' && inStr) {
      cur += c;
      escaped = true;
      continue;
    }
    if (c === '"') {
      inStr = !inStr;
      cur += c;
      continue;
    }
    if (c === ',' && !inStr) {
      parts.push(cur.trim());
      cur = '';
      continue;
    }
    cur += c;
  }
  if (cur.trim() !== '') parts.push(cur.trim());
  return parts;
}

function parseValue(raw, where) {
  const v = raw.trim();
  if (v === '') throw new Error(`${where}：缺少值`);

  if (v.startsWith('"')) return parseString(v, where);
  if (v === 'true') return true;
  if (v === 'false') return false;
  if (/^[+-]?\d+$/.test(v)) return parseInt(v, 10);
  if (/^[+-]?\d*\.\d+([eE][+-]?\d+)?$/.test(v)) return parseFloat(v);

  if (v.startsWith('[')) {
    if (!v.endsWith(']')) throw new Error(`${where}：数组必须以 ] 闭合，得到 ${v}`);
    const inner = v.slice(1, -1).trim();
    if (inner === '') return [];
    return splitArray(inner).map((item, i) => {
      if (item === '') throw new Error(`${where}：数组第 ${i + 1} 项为空`);
      return parseValue(item, `${where}[${i}]`);
    });
  }

  throw new Error(`${where}：不支持的值 ${v}（字符串必须加引号）`);
}

/**
 * @param {string} text
 * @returns {Record<string, unknown>} 展平的表：{'meta.name': 'x', 'run.profile': 'lms'}
 */
function parse(text) {
  const out = {};
  let table = '';

  text.split(/\r?\n/).forEach((line, i) => {
    const where = `第 ${i + 1} 行`;
    const body = stripComment(line).trim();
    if (body === '') return;

    const t = body.match(TABLE);
    if (t) {
      table = t[1];
      if (Object.keys(out).some((k) => k.startsWith(`${table}.`))) {
        throw new Error(`${where}：表 [${table}] 重复定义`);
      }
      return;
    }

    const kv = body.match(KEY);
    if (!kv) throw new Error(`${where}：既不是表头也不是 key = value，得到 ${body}`);

    const key = table ? `${table}.${kv[1]}` : kv[1];
    if (key in out) throw new Error(`${where}：键 ${key} 重复定义`);
    out[key] = parseValue(kv[2], `${where}（${key}）`);
  });

  return out;
}

/** 按前缀取子表：subtree({'a.b': 1, 'a.c': 2}, 'a') → {b: 1, c: 2} */
function subtree(flat, prefix) {
  const out = {};
  const p = `${prefix}.`;
  for (const [k, v] of Object.entries(flat)) {
    if (k.startsWith(p)) out[k.slice(p.length)] = v;
  }
  return out;
}

module.exports = { parse, subtree };
