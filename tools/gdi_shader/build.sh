#!/bin/sh
# Makes src/nvidia/src/gdi/program.rs from shader.rs and src/nvidia/src/gdi/pixel.rs.
#   CUDA_BIN=<folder with ptxas and nvdisasm (cuda_nvcc and cuda_nvdisasm 12.8)> sh tools/gdi_shader/build.sh [--check]
# rustc needs the nvptx64-nvidia-cuda target. With --check the file stays, and the script fails when it would be another one.
set -eu
cd "$(dirname "$0")/../.."
: "${CUDA_BIN:?the folder with ptxas and nvdisasm}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
RUSTC_BOOTSTRAP=1 rustc --edition 2021 --target nvptx64-nvidia-cuda -C opt-level=3 -C panic=abort \
    -C overflow-checks=off --crate-type lib --emit asm="$work/gdi.ptx" tools/gdi_shader/shader.rs
# All pointers of the shader are addresses in the memory of the card: without this, each access looks for the window first.
sed -i -E 's/\b(ld|st)\.(u8|b8|u32|b32)\b/\1.global.\2/' "$work/gdi.ptx"
"$CUDA_BIN/ptxas" -m64 -arch=sm_75 -O3 -o "$work/gdi.cubin" "$work/gdi.ptx"
"$CUDA_BIN/nvdisasm" -c "$work/gdi.cubin" >"$work/gdi.sass"
python3 tools/gdi_shader/program.py "$work/gdi.cubin" "$work/gdi.sass" >"$work/program.rs"
to=src/nvidia/src/gdi/program.rs
if [ "${1:-}" = --check ]; then
    cmp "$work/program.rs" "$to"
else
    cp "$work/program.rs" "$to"
fi
