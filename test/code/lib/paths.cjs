// 路径约定：所有产物位置的唯一来源
//
// 四类资产严格分离：
//   test/code/        可执行逻辑（分层：lib / smoke / bench / eval / scenario / tools）
//   test/data/        数据资产（跨运行存活，分层复用）
//   test/config/      配置（base + profiles + scenarios 声明）
//   test/runs/        运行产物（每次运行一个自包含目录，整目录可删）
//
// 所有路径对外返回相对仓库根的 POSIX 路径，因为 napi 侧会 process.chdir(repoRoot)，
// db_path / log_dir 必须相对仓库根解析。

const fs = require('fs');
const path = require('path');
const { execSync } = require('child_process');

const TEST_DIR = path.resolve(__dirname, '..', '..');
const REPO_ROOT = path.resolve(TEST_DIR, '..');
const CODE_DIR = path.join(TEST_DIR, 'code');
const DATA_DIR = path.join(TEST_DIR, 'data');
const CONFIG_DIR = path.join(TEST_DIR, 'config');

/** 所有运行产物：runs/<时间戳>-<场景名>/ */
const RUNS_DIR = path.join(TEST_DIR, 'runs');
/** 历史产物目录（重构前），只读，不再写入 */
const OUT_DIR = path.join(TEST_DIR, 'out');

/** 数据分层 */
const CACHE_DIR = path.join(DATA_DIR, 'cache');
const CORPUS_DIR = path.join(DATA_DIR, 'corpus');
const DATASET_DIR = path.join(DATA_DIR, 'datasets');
const LONGTERM_DIR = path.join(DATA_DIR, 'longterm');
const SNAPSHOT_DIR = path.join(DATA_DIR, 'snapshots');
const LOG_DIR = path.join(DATA_DIR, 'logs');

/** 绝对路径 → 相对仓库根的 POSIX 路径（napi 侧 cwd = REPO_ROOT） */
const rel = (abs) => path.relative(REPO_ROOT, abs).split(path.sep).join('/');

/** 本地时间戳 YYYYMMDD-HHMMSS —— 精确到秒，避免同一分钟内两次运行撞目录 */
function stamp(d = new Date()) {
  const p = (n) => String(n).padStart(2, '0');
  return (
    `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}` +
    `-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`
  );
}

/** 文件名片段：小写、非字母数字折叠成单短横线 */
const slug = (s) =>
  String(s)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '') || 'x';

/**
 * 向量缓存路径
 *
 * 键 = 后端 + 模型 + 维度 + 数据集 + 数据集来源哈希。
 *
 * 为什么要这几项：
 *   - backend/model：换模型 → 完全不同的向量空间
 *   - dim：最便宜的兜底，防「同维度不同模型」漏检时的部分命中
 *   - dataset/sourceHash：数据集重新生成 → 自动换代，旧缓存可删；
 *     同一数据集的不同规模（100 / 5000）共用一份缓存，因为前缀相同
 *
 * 不包含记忆系统配置（水量、阻力、分配…）——那些正是要靠缓存复用才跑得快的。
 */
function cachePath(identity, dataset) {
  const { backend, model, dim } = identity;
  const { id, sourceHash } = dataset;
  const name =
    `${slug(backend)}-${slug(model)}-${dim}-${slug(id)}-${String(sourceHash).slice(0, 8)}` +
    '.jsonl';
  return path.join(CACHE_DIR, name);
}

/** 长期全链路库（跨运行存活，模拟真实用户长期使用） */
const MAIN_DB = path.join(LONGTERM_DIR, 'main.tdb');
const MAIN_HISTORY = path.join(LONGTERM_DIR, 'main.history.jsonl');

/**
 * 新建一次运行的产物目录：out/<时间戳>-<脚本>[-<标签>]/
 *   meta.json   配置快照 + git commit + 参数 + 耗时
 *   db/         该次运行的库
 *   logs/       该次运行的日志与指标
 *   result.json 结果（由脚本自行写入）
 */
function newRun(script, tag) {
  const name = tag ? `${stamp()}-${script}-${tag}` : `${stamp()}-${script}`;
  // DAYU_RUN_DIR 由 code/runner.cjs 注入：runner 已经建好目录时，脚本沿用同一个
  const dir = process.env.DAYU_RUN_DIR || path.join(RUNS_DIR, name);
  const dbDir = path.join(dir, 'db');
  const logDir = path.join(dir, 'logs');
  fs.mkdirSync(dbDir, { recursive: true });
  fs.mkdirSync(logDir, { recursive: true });
  return {
    name,
    dir,
    dbDir,
    logDir,
    dbPath: path.join(dbDir, 'main.tdb'),
    metaPath: path.join(dir, 'meta.json'),
    resultPath: path.join(dir, 'result.json'),
  };
}

/**
 * 列出所有运行目录（新 → 旧）
 *
 * 同时扫 runs/（新位置）与 out/（重构前的历史产物）。离线分析脚本
 * （relevance-rate / relevance-scale / relevance-compare）依赖这个列表，
 * 历史数字不能因为目录搬家而消失。
 */
function listRuns() {
  const scan = (root, legacy) => {
    if (!fs.existsSync(root)) return [];
    return fs
      .readdirSync(root)
      .map((name) => path.join(root, name))
      .filter((dir) => fs.existsSync(path.join(dir, 'meta.json')))
      .map((dir) => ({
        dir,
        name: path.basename(dir),
        legacy,
        meta: readJson(path.join(dir, 'meta.json')),
        resultPath: path.join(dir, 'result.json'),
      }));
  };
  return [...scan(RUNS_DIR, false), ...scan(OUT_DIR, true)].sort((a, b) =>
    b.name.localeCompare(a.name),
  );
}

function readJson(p) {
  try {
    return JSON.parse(fs.readFileSync(p, 'utf8'));
  } catch (e) {
    if (e.code === 'ENOENT') return null;
    throw new Error(`读取 ${p} 失败：${e.message}`);
  }
}

function writeJson(p, value) {
  fs.writeFileSync(p, JSON.stringify(value, null, 2), 'utf8');
}

/** 当前 git 提交（用于把结果钉到代码版本上） */
function gitCommit() {
  try {
    const head = execSync('git rev-parse --short HEAD', { cwd: REPO_ROOT, encoding: 'utf8' }).trim();
    const dirty = execSync('git status --porcelain', { cwd: REPO_ROOT, encoding: 'utf8' }).trim() !== '';
    return { commit: head, dirty };
  } catch {
    return { commit: 'unknown', dirty: null };
  }
}

/** 清空某个库的全部分片文件 */
function clearDb(dbPath) {
  const dir = path.dirname(dbPath);
  const base = path.basename(dbPath);
  if (!fs.existsSync(dir)) return 0;
  const hits = fs.readdirSync(dir).filter((f) => f === base || f.startsWith(`${base}.`));
  for (const f of hits) fs.unlinkSync(path.join(dir, f));
  return hits.length;
}

/** 某个库当前占用的全部字节数 */
function dbBytes(dbPath) {
  const dir = path.dirname(dbPath);
  const base = path.basename(dbPath);
  if (!fs.existsSync(dir)) return 0;
  return fs
    .readdirSync(dir)
    .filter((f) => f === base || f.startsWith(`${base}.`))
    .reduce((s, f) => s + fs.statSync(path.join(dir, f)).size, 0);
}

module.exports = {
  TEST_DIR,
  REPO_ROOT,
  CODE_DIR,
  DATA_DIR,
  CONFIG_DIR,
  RUNS_DIR,
  OUT_DIR,
  CACHE_DIR,
  CORPUS_DIR,
  DATASET_DIR,
  LONGTERM_DIR,
  SNAPSHOT_DIR,
  LOG_DIR,
  rel,
  stamp,
  cachePath,
  MAIN_DB,
  MAIN_HISTORY,
  newRun,
  listRuns,
  readJson,
  writeJson,
  gitCommit,
  clearDb,
  dbBytes,
};
