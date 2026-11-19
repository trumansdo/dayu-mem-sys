#!/usr/bin/env bash
# 构建环境设置（cygwin bash → MSVC toolchain）
#
# 用法：
#   source scripts/build-env.sh
#   cargo check -p dayu-embedding --features gguf
#
# 为什么需要这个脚本：
#   cygwin 的 bash 不会自动加载 MSVC 的 vcvars64.bat，而 llama-cpp-sys-2
#   用 cl.exe 编译 vendored llama.cpp，缺 INCLUDE 会报 `stdbool.h: No such file`。
#   `cmd //c vcvars64.bat && set` 在 cygwin 下拿不到环境（cmd 的交互模式问题），
#   所以这里直接手工拼出 INCLUDE / LIB / PATH。
#
# 路径硬编码说明：VS Build Tools 与 Windows SDK 的版本号会随升级变化，
# 本机固定为 MSVC 14.40.33807 + SDK 10.0.22621.0。升级后需同步改这里。

# ---- 本机固定路径 ----
_VS_ROOT="D:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools"
_MSVC_VER="14.40.33807"
_SDK_ROOT="C:/Program Files (x86)/Windows Kits/10"
_SDK_VER="10.0.22621.0"

_MSVC_INC="${_VS_ROOT}/VC/Tools/MSVC/${_MSVC_VER}/include"
_MSVC_LIB="${_VS_ROOT}/VC/Tools/MSVC/${_MSVC_VER}/lib/x64"
_MSVC_BIN="${_VS_ROOT}/VC/Tools/MSVC/${_MSVC_VER}/bin/HostX64/x64"

_SDK_INC="${_SDK_ROOT}/Include/${_SDK_VER}"
_SDK_LIB="${_SDK_ROOT}/Lib/${_SDK_VER}"

# ---- 存在性检查 ----
for _p in "$_MSVC_INC" "$_MSVC_BIN" "$_SDK_INC/ucrt"; do
    if [ ! -d "$(cygpath -u "$_p")" ]; then
        echo "[build-env] 缺少目录：$_p" >&2
        echo "[build-env] 若 VS/SDK 已升级，请更新本脚本顶部的版本号" >&2
        return 1 2>/dev/null || exit 1
    fi
done

# ---- 导出（Windows 路径 + 分号分隔，cl.exe 要求）----
export INCLUDE="${_MSVC_INC};${_SDK_INC}/ucrt;${_SDK_INC}/shared;${_SDK_INC}/um;${_SDK_INC}/winrt"
export LIB="${_MSVC_LIB};${_SDK_LIB}/ucrt/x64;${_SDK_LIB}/um/x64"

# cl.exe / link.exe 必须在 PATH 里（cc-rs 会用绝对路径调 cl，但 link 需要）
case ":$PATH:" in
    *":${_MSVC_BIN}:"*) ;;
    *) export PATH="${_MSVC_BIN}:$PATH" ;;
esac

# ---- 工具链与 Cargo ----
export CARGO_HOME="D:/dev_program/rust/.cargo"
export LIBCLANG_PATH="D:/Program Files/LLVM/bin"

# cmake 必须用这个（cygwin 自带的是坏的）
_CMAKE_BIN="D:/dev_program/cmake-3.27.7-windows-x86_64/bin"
case ":$PATH:" in
    *":${_CMAKE_BIN}:"*) ;;
    *) export PATH="${_CMAKE_BIN}:$PATH" ;;
esac

# ---- 清理可能干扰的变量 ----
# 设了 CC/CXX 会让 cc-rs 走非 MSVC 分支；设了 CMAKE_GENERATOR 会让 cmake 缓存错生成器
unset CC CXX CMAKE_GENERATOR CMAKE_MAKE_PROGRAM

echo "[build-env] MSVC ${_MSVC_VER} + SDK ${_SDK_VER} 就绪"
