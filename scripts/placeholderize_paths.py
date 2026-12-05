#!/usr/bin/env python3
"""把文档里的本地绝对路径换成占位符。

只处理给人看的文档（README / PROGRESS / docs/*.md）。
test/artifacts 与 test/data 是实验产物，不动。
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# 顺序敏感：长串先匹配，否则 `D:\code_space\rust\ztool` 会先吃掉前缀
RULES: list[tuple[str, str]] = [
    # 本仓库（两种斜杠写法）
    (r"D:\\code_space\\rust\\dayu-mem-sys", "<repo_dir>"),
    (r"D:/code_space/rust/dayu-mem-sys", "<repo_dir>"),
    (r"D:\\code_space\\rust\\ztool\\dayu-mem-sys", "<repo_dir>"),
    (r"D:/code_space/rust/ztool/dayu-mem-sys", "<repo_dir>"),
    # 上游聚合仓库
    (r"D:\\code_space\\rust\\ztool", "<ztool_dir>"),
    (r"D:/code_space/rust/ztool", "<ztool_dir>"),
    # 兄弟项目
    (r"D:\\code_space\\other\\locomo", "<locomo_dir>"),
    (r"D:/code_space/other/locomo", "<locomo_dir>"),
    (r"D:\\code_space\\other\\memory-core-eval", "<eval_dir>"),
    (r"D:/code_space/other/memory-core-eval", "<eval_dir>"),
    # 代码根
    (r"D:\\code_space", "<code_dir>"),
    (r"D:/code_space", "<code_dir>"),
    # 工具链
    (r"D:\\dev_program\\rust\\.cargo", "<cargo_home>"),
    (r"D:/dev_program/rust/.cargo", "<cargo_home>"),
    (r"D:\\dev_program\\miniforge3", "<miniforge_dir>"),
    (r"D:/dev_program/miniforge3", "<miniforge_dir>"),
    (r"D:\\dev_program\\cygwin64\\tmp", "<tmp_dir>"),
    (r"D:\\dev_program\\cygwin64", "<cygwin_dir>"),
    (r"D:/dev_program/cygwin64", "<cygwin_dir>"),
    (r"D:\\dev_program", "<dev_dir>"),
    (r"D:/dev_program", "<dev_dir>"),
    # 构建目录与临时目录
    (r"D:\\lt\b", "<target_dir>"),
    (r"D:/lt\b", "<target_dir>"),
    (r"D:\\tmp\b", "<tmp_dir>"),
    (r"D:/tmp\b", "<tmp_dir>"),
    # 用户目录
    (r"C:\\Users\\Truma\\.dsh", "<dsh_dir>"),
    (r"C:/Users/Truma/.dsh", "<dsh_dir>"),
    (r"C:\\Users\\Truma", "<home_dir>"),
    # 模型与数据
    (r"E:\\data\\.lmstudio", "<lmstudio_dir>"),
    (r"E:/data/.lmstudio", "<lmstudio_dir>"),
    (r"E:\\dev_data\\huggingface_models", "<hf_models_dir>"),
    (r"E:/dev_data/huggingface_models", "<hf_models_dir>"),
    (r"D:\\program_data\\hugging_face", "<hf_cache_dir>"),
    (r"D:/program_data/hugging_face", "<hf_cache_dir>"),
]

TARGETS = [
    "README.md",
    "PROGRESS.md",
    "crates/dayu-serve/PROGRESS.md",
    "docs/13-嵌入后端.md",
    "docs/14-测试体系.md",
    "docs/17-静态链接与CRT.md",
    "packages/dayu-dsh-plugin/README.md",
    "test/README.md",
    "test/scenarios/README.md",
]

def main() -> int:
    total = 0
    for rel in TARGETS:
        path = ROOT / rel
        if not path.is_file():
            print(f"跳过（不存在）：{rel}", file=sys.stderr)
            continue
        text = path.read_text(encoding="utf-8")
        hits = 0
        for pattern, repl in RULES:
            text, n = re.subn(pattern, repl, text)
            hits += n
        if hits:
            path.write_text(text, encoding="utf-8", newline="")
            print(f"{rel}: {hits} 处")
            total += hits
    print(f"--- 合计 {total} 处 ---")
    return 0

if __name__ == "__main__":
    sys.exit(main())
