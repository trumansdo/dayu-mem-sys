/**
 * 工具结果提炼。
 *
 * ## 为什么需要
 *
 * 工具输出是**现场材料**，不是**记忆**。一次 `read` 返回 4000 字符会被
 * `chunk_text` 切成 29 个球、28 根管道——三轮对话就积了 723 根管道，
 * 而其中真正值得记住的可能只有一句「读的是 config.yaml，里面 timeout 是 30」。
 *
 * 所以归档前先提炼成「做了什么 + 结果特征」，原文不入库：
 * 工具可重跑，明天 `cat` 出来的可能就不是今天这份了。
 *
 * ## 为什么是纯规则
 *
 * 提炼要**可预测、可测试、零延迟**。用 LLM 提炼会引入三个问题：
 * 每轮多一次推理（慢 + 贵）、结果不确定（同一输入两次不同）、
 * 失败时无兜底。规则提炼做不到「理解」，但能做到「稳定地少丢信息」。
 *
 * ## 边界
 *
 * - **不改模型看到的内容**：`tools/post-execute` 只观察，不 `return { content }`。
 *   改 content 会让模型基于提炼版推理，规则提炼一旦有误就污染整个对话。
 * - **不存原文**：工具可重跑；真要回源，模型自己会再调一次。
 */

/** 提炼结果 */
export interface Digest {
  /** 一句话：做了什么（含关键参数） */
  action: string
  /** 结果特征：几行、几处、退出码 */
  outcome: string
}

/** 提炼输入的最小面（对齐 dsh 的 `ToolExecution` / `ToolExecutionResult`） */
export interface DigestInput {
  /** 工具名 */
  name: string
  /** 已解析的参数 */
  args: unknown
  /** 模型看到的内容块 */
  content: readonly ContentBlockLike[]
  /** 结构化返回值（工具没给时为 undefined） */
  value?: unknown
  /** 是否失败 */
  isError: boolean
  /** 失败信息 */
  error?: { message?: string; code?: string }
}

/** 内容块最小面 */
export interface ContentBlockLike {
  type?: string
  text?: string
}

/**
 * 结果特征里最多保留多少字符。
 *
 * 卡在 100 是为了让 `renderDigest` 的整句落在内核默认的 `max_chars = 170`
 * 以内——超过就会被 `chunk_text` 再切成多个球，一条工具调用变成三条记忆。
 */
const OUTCOME_MAX_CHARS = 90;

/** 参数摘要最多保留多少字符（同理，为整句长度留预算） */
const ARGS_MAX_CHARS = 50;

/**
 * 提炼一次工具调用。
 *
 * 返回 `undefined` 表示这次调用不值得归档——目前只有一种情况：
 * 工具成功且**没有任何输出**（比如空的 `ls`）。失败永远归档，
 * 因为错误是记忆：「我以为这里有，其实没有」。
 */
export function digest(input: DigestInput): Digest | undefined {
  const text = contentText(input.content);
  const failed = input.isError || input.error !== undefined;

  if (!failed && text.length === 0 && input.value === undefined) {
    return undefined;
  }

  const action = describeAction(input.name, input.args);
  const outcome = failed
    ? describeFailure(input.error, text)
    : describeSuccess(input.name, input.value, text);

  return { action, outcome };
}

/** 整句硬上限：内核默认 `max_chars = 170`，超了会被再切成多条 */
const RENDER_MAX_CHARS = 170;

/**
 * 把提炼结果渲染成一条可归档的文本。
 *
 * 末段兜底截到 `RENDER_MAX_CHARS`：`action` 和 `outcome` 各自的预算加起来
 * 可能超（中文全角标点比 ASCII 占位多），这里统一收口，保证调用方拿到的
 * 就是一条能落成单个球的内容。
 */
export function renderDigest(d: Digest): string {
  const one = `${d.action}；${d.outcome}`;
  return one.length <= RENDER_MAX_CHARS
    ? one
    : `${one.slice(0, RENDER_MAX_CHARS - 1)}…`;
}

// ============================================================
// 动作描述
// ============================================================

/**
 * 描述「做了什么」。
 *
 * 优先用工具名 + 关键参数（路径、模式、命令），
 * 参数取不到就只报工具名——宁可信息少，不要编。
 */
function describeAction(name: string, args: unknown): string {
  const a = asRecord(args);
  if (a === undefined) return name;

  // 路径类：read / write / edit / ls / find
  const path = firstString(a, ['path', 'file_path', 'filePath', 'file', 'dir', 'directory']);
  // 命令类：bash / shell
  const command = firstString(a, ['command', 'cmd', 'script']);
  // 搜索类：grep / search
  const pattern = firstString(a, ['pattern', 'query', 'regex']);

  if (command !== undefined) {
    return `${name}：${clip(command, ARGS_MAX_CHARS)}`;
  }
  if (pattern !== undefined) {
    const where = path === undefined ? '' : ` in ${clip(path, 60)}`;
    return `${name}：${clip(pattern, 80)}${where}`;
  }
  if (path !== undefined) {
    return `${name}：${clip(path, ARGS_MAX_CHARS)}`;
  }
  return name;
}

// ============================================================
// 结果描述
// ============================================================

/** 成功：报「产出了什么」——行数 / 匹配数 / 字符数 */
function describeSuccess(name: string, value: unknown, text: string): string {
  const lines = text.length === 0 ? 0 : text.split('\n').length;
  const v = asRecord(value);

  // 结构化 value 优先：工具自己知道「几处匹配」
  if (v !== undefined) {
    const count = firstNumber(v, ['count', 'total', 'matches', 'numFound', 'length']);
    if (count !== undefined) {
      return `${count} 项（${clip(text, OUTCOME_MAX_CHARS)}）`;
    }
    const items = Array.isArray(v['items']) ? v['items'] : Array.isArray(v['results']) ? v['results'] : undefined;
    if (items !== undefined) {
      return `${items.length} 项（${clip(text, OUTCOME_MAX_CHARS)}）`;
    }
  }

  if (text.length === 0) return '无输出';
  return `${lines} 行 / ${text.length} 字符（${clip(text, OUTCOME_MAX_CHARS)}）`;
}

/** 失败：报「错在哪」——错误码 + 首行 */
function describeFailure(error: DigestInput['error'], text: string): string {
  const parts: string[] = [];
  if (error?.code !== undefined && error.code.length > 0) parts.push(error.code);
  if (error?.message !== undefined && error.message.length > 0) {
    parts.push(clip(error.message, OUTCOME_MAX_CHARS));
  } else if (text.length > 0) {
    parts.push(clip(text, OUTCOME_MAX_CHARS));
  }
  return parts.length === 0 ? '失败（无错误信息）' : `失败：${parts.join(' · ')}`;
}

// ============================================================
// 小工具
// ============================================================

/** 把内容块拼成纯文本 */
function contentText(blocks: readonly ContentBlockLike[]): string {
  const parts: string[] = [];
  for (const b of blocks) {
    // 只取 `type: 'text'`：`reasoning` 块也有 `text` 字段，但那是思考过程
    if (b.type === 'text' && typeof b.text === 'string' && b.text.length > 0) {
      parts.push(b.text);
    }
  }
  return parts.join('\n').trim();
}

function asRecord(v: unknown): Record<string, unknown> | undefined {
  if (v === null || typeof v !== 'object' || Array.isArray(v)) return undefined;
  return v as Record<string, unknown>;
}

function firstString(rec: Record<string, unknown>, keys: readonly string[]): string | undefined {
  for (const k of keys) {
    const v = rec[k];
    if (typeof v === 'string' && v.length > 0) return v;
  }
  return undefined;
}

function firstNumber(rec: Record<string, unknown>, keys: readonly string[]): number | undefined {
  for (const k of keys) {
    const v = rec[k];
    if (typeof v === 'number' && Number.isFinite(v)) return v;
  }
  return undefined;
}

/** 截断并标出省略 */
function clip(s: string, max: number): string {
  const one = s.replace(/\s+/g, ' ').trim();
  return one.length <= max ? one : `${one.slice(0, max - 1)}…`;
}
