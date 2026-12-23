#!/usr/bin/env python3
"""Record NVIDIA's `EXEC_GENERIC_BOOTLOADER` handler for `turing_gmc.rs`.

`kgspLoadAndExecuteGenericBootloader_TU102`, `s_setupLoader`, `s_setupLoaderAperture`, `s_dmemCopyTo_TU102` and
`s_imemCopyTo_TU102` are cut out of `src/kernel/gpu/gsp/arch/turing/kernel_gsp_falcon_tu102.c`, and
`kflcnDisableCtxReq_TU102`, `kflcnMaskImemAddr_TU102` and `kflcnMaskDmemAddr_TU102` out of
`src/kernel/gpu/falcon/arch/turing/kernel_falcon_tu102.c`, of NVIDIA's open kernel modules, and compiled with that
tree's flags and the TU102 register headers against a register file that logs every access. The GSP falcon is
configured as `kgspConfigureFalcon_TU102` does. The HAL calls that are procedures of their own (suspend wait, reset,
start, halt wait, core resume) log their name and can be made to fail. `ksec2GetGenericBlUcode_HAL` hands out a
stand-in bootloader, so the trace shows where the code goes in IMEM and how it is tagged.

Scenarios: every aperture (FB, cached and uncached system memory) and refused ones, `ctxDma` 0, 7 and 8, a wrong
descriptor size, each composite step failing, a TRANSCFG with stray bits, and an IMEM smaller than the bootloader.

Needs a Unix-like system with gcc (WSL will do) and a checkout of the release in the header of the vectors:

    python3 tools/oracle_gmc_generic_bl.py --root /path/to/open-gpu-kernel-modules --check

`--check` compares with the tracked `src/nvidia/src/gpu/turing_gmc_vectors.rs`; without it the file is written, or the
one of `--out`. From the tools of the same name in nvdriver #1818 by Florian Hänel, in one file.
"""
import argparse
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile

VECTORS = Path(__file__).resolve().parents[1] / "src/nvidia/src/gpu/turing_gmc_vectors.rs"
PRELUDE_SOURCE = "src/kernel/gpu/gsp/message_queue_cpu.c"
DEFINES = ("-DNVCPU_X86_64", "-DNV_LINUX", "-DNVOS_IS_UNIX")

HARNESS = r"""
#include <stdatomic.h>
#include <stdio.h>
#include <stddef.h>
#include <string.h>
@@PRELUDE@@
#include "gpu/falcon/kernel_falcon.h"
@@HEADERS@@

static NvU32 regFile[0x4000];
static const char *failStep = "";
@@STATE@@
static NvU32 rd(NvU32 a)
{
    NvU32 v = regFile[(a - 0x110000) / 4];
@@RD_FILTER@@
    printf("R %u %u\n", a, v);
    return v;
}
static void wr(NvU32 a, NvU32 v) { printf("W %u %u\n", a, v); regFile[(a - 0x110000) / 4] = v; }
static NV_STATUS op(const char *name) { printf("%s\n", name); return strcmp(failStep, name) ? NV_OK : NV_ERR_TIMEOUT; }

static KernelFalcon flcn;

#undef NV_PRINTF
#define NV_PRINTF(...) do { } while (0)
#undef DBG_BREAKPOINT
#define DBG_BREAKPOINT() do { } while (0)
#undef NV_ASSERT_OK_OR_RETURN
#define NV_ASSERT_OK_OR_RETURN(e) do { NV_STATUS s_ = (e); if (s_ != NV_OK) return s_; } while (0)
#undef GPU_REG_RD32
#define GPU_REG_RD32(g, a) rd(a)
#undef GPU_REG_WR32
#define GPU_REG_WR32(g, a, v) wr((a), (v))
#undef kflcnRegRead_HAL
#define kflcnRegRead_HAL(g, f, o) rd((f)->registerBase + (o))
#undef kflcnRegWrite_HAL
#define kflcnRegWrite_HAL(g, f, o, v) wr((f)->registerBase + (o), (v))
#undef kflcnDisableCtxReq_HAL
#define kflcnDisableCtxReq_HAL(g, f) kflcnDisableCtxReq_TU102(g, f)
#undef kgspWaitForProcessorSuspend_HAL
#define kgspWaitForProcessorSuspend_HAL(g, k, b) op("SUSPEND")
#undef kflcnReset_HAL
#define kflcnReset_HAL(g, f) op("RESET")
#undef kflcnStartCpu_HAL
#define kflcnStartCpu_HAL(g, f) (void)op("START")
#undef kflcnWaitForHalt_HAL
#define kflcnWaitForHalt_HAL(g, f, t, fl) op("HALT")
#undef kgspExecuteCoreResume_HAL
#define kgspExecuteCoreResume_HAL(g, k) op("RESUME")
#undef staticCast
#define staticCast(p, T) (&flcn)
@@MACROS@@

@@FUNCS@@

int main(void)
{
@@MAIN@@
    return 0;
}
"""


def tree_version(root: Path) -> str:
    text = (root / "version.mk").read_text()
    m = re.search(r"^NVIDIA_VERSION\s*=\s*(\S+)", text, re.MULTILINE)
    return m.group(1) if m else ""


def makefile_flags(rm: Path) -> list:
    """`CFLAGS +=` include paths, defines and forced includes of src/nvidia/Makefile, made absolute."""
    text = (rm / "Makefile").read_text().splitlines()
    mbed = ""
    for line in text:
        m = re.match(r"\s*MBEDTLS_VERSION\s*\??:?=\s*(\S+)", line)
        if m:
            mbed = m.group(1)
    common = (rm / ".." / "common").resolve()
    flags = []
    for line in text:
        m = re.match(r"\s*CFLAGS\s*\+=\s*(.*)", line)
        if not m:
            continue
        if m.group(1).strip() == "$(CONDITIONAL_CFLAGS)":
            continue  # code generation and hardening flags only (-fcf-protection, -fno-jump-tables, ...)
        # one line may carry several flags (`CFLAGS += -I a -I b -DX`): split into tokens first and expand the path
        # variables inside each, so a path with a space stays one argument
        tokens = [t.replace("$(SRC_COMMON)", str(common)).replace("$(MBEDTLS_VERSION)", mbed)
                  for t in shlex.split(m.group(1), comments=True)]
        if any("$(" in t for t in tokens):
            # an unresolved variable could hide -D/-I flags the probe needs: refuse rather than drop them
            raise SystemExit(f"{rm / 'Makefile'}: cannot expand `{line.strip()}`; extend makefile_flags")
        i = 0
        while i < len(tokens):
            tok = tokens[i]
            if tok in ("-I", "-include"):
                if i + 1 >= len(tokens):
                    raise SystemExit(f"{rm / 'Makefile'}: `{tok}` without an argument in `{line.strip()}`")
                arg = tokens[i + 1]
                i += 2
            elif tok.startswith("-I") or (tok.startswith("-include") and len(tok) > len("-include")):
                arg = tok[len("-include"):] if tok.startswith("-include") else tok[2:]
                tok = "-include" if tok.startswith("-include") else "-I"
                i += 1
            else:
                if tok.startswith("-D"):
                    flags.append(tok.replace('"', ''))
                i += 1  # code generation and warning flags do not change what the probe sees
                continue
            if tok == "-I":
                flags.append("-I" + (arg if arg.startswith("/") else str((rm / arg).resolve())))
            else:
                flags += ["-include", arg]
    return flags


def function(text: str, name: str) -> str:
    """The definition of `name` (its parameter list followed by `{`, not a declaration's `;`), including a return
    type written on the line(s) before its name."""
    for m in re.finditer(r"^[^\n]*\b" + re.escape(name) + r"\s*\(", text, re.MULTILINE):
        # the parameter list's closing parenthesis, then the first `{` or `;` after it
        depth, k = 0, m.end() - 1
        while k < len(text):
            depth += {"(": 1, ")": -1}.get(text[k], 0)
            if depth == 0:
                break
            k += 1
        after = re.search(r"[{;]", text[k:])
        if after and after.group(0) == "{":
            break
    else:
        raise SystemExit(f"{name}: no definition found")
    start = m.start()
    while start > 0:
        prev = text.rfind("\n", 0, start - 1) + 1
        line = text[prev:start - 1].strip()
        if not line or line.endswith((";", "}", "*/")) or line.startswith(("#", "//", "*")):
            break
        start = prev
    m = re.compile(r"[\s\S]*?\b" + re.escape(name) + r"\s*\(").match(text, start)
    i = text.index("{", m.end())
    depth = 0
    for j in range(i, len(text)):
        depth += {"{": 1, "}": -1}.get(text[j], 0)
        if depth == 0:
            return text[start:j + 1]
    raise SystemExit(name)


def harness(root: Path, slots: dict) -> str:
    """`HARNESS` with the tree's own macro prelude and the tool's slots (`HEADERS`, `STATE`, `RD_FILTER`, `MACROS`,
    `FUNCS`, `MAIN`; an absent one is empty)."""
    prelude = [line for line in (root / "src/nvidia" / PRELUDE_SOURCE).read_text().splitlines()[:150]
               if re.match(r"#(include|define|undef)\b", line)]
    text = HARNESS
    for k, v in {"PRELUDE": "\n".join(prelude), "HEADERS": "", "STATE": "", "RD_FILTER": "", "MACROS": "",
                 "FUNCS": "", "MAIN": "", **slots}.items():
        text = text.replace(f"@@{k}@@", v)
    return text


def run(root: Path, text: str, exe_name: str) -> str:
    """Compiles the harness with the tree's flags and returns what it prints."""
    rm = root / "src/nvidia"
    with tempfile.TemporaryDirectory() as tmp:
        src, exe = Path(tmp) / f"{exe_name}.c", Path(tmp) / exe_name
        src.write_text(text)
        flags = ["-std=gnu11", "-w", *DEFINES, *makefile_flags(rm), "-I", str(rm / "arch/nvalloc/common/inc"),
                 "-I", str(root / "src/common/inc/swref")]
        r = subprocess.run(["gcc", *flags, "-include", "stdatomic.h", str(src), "-o", str(exe)],
                           cwd=rm, capture_output=True, text=True)
        if r.returncode != 0:
            sys.stderr.write(r.stderr[-8000:])
            raise SystemExit("compile failed")
        return subprocess.run([str(exe)], capture_output=True, text=True, check=True).stdout


def header(script: str, version: str, sources: str) -> str:
    return (f"// Generated by tools/{script} from NVIDIA open-gpu-kernel-modules {version} "
            f"({sources}); do not edit.")


def trace_lines(trace: str) -> list:
    return ["#[rustfmt::skip]", "pub(super) const TRACE: &[&str] = &[",
            *[f'    "{line}",' for line in trace.splitlines()], "];"]


# bootloader stand-in: image bytes (i * 29 + 11) & 0xff, start tag 0xfd
BL_IMAGE_BYTES = 0x300
BL_START_TAG = 0xfd
ADDR_SYSMEM, ADDR_FBMEM = 1, 2
CACHED, UNCACHED = 0, 1
HWCFG = 0x0420_0100  # IMEM_SIZE 0x100 blocks, stray bits above it
# (name, [ctxDma, dmemDescSize, addrSpace, cpuCacheAttrib, HWCFG, TRANSCFG(ctxDma) before, BL code size], fail)
BASE = [4, 0x54, ADDR_FBMEM, UNCACHED, HWCFG, 0, 0x200]


def case(name, fail="", **kw):
    p = list(BASE)
    for k, v in kw.items():
        p[["ctx", "size", "space", "cache", "hwcfg", "cfg", "code"].index(k)] = v
    return (name, p, fail)


CASES = [
    case("fb"),
    case("sysmem_cached", space=ADDR_SYSMEM, cache=CACHED),
    case("sysmem_uncached", space=ADDR_SYSMEM, cache=UNCACHED),
    case("sysmem_bad_cache", space=ADDR_SYSMEM, cache=2),
    case("unknown_space", space=0),
    case("ctx_dma_0", ctx=0),
    case("ctx_dma_7", ctx=7),
    case("ctx_dma_8", ctx=8),
    case("desc_size_wrong", size=0x50),
    case("transcfg_stray_bits", cfg=0xa5a5_a5a7),
    case("code_size_unaligned", code=0x1f4),
    case("imem_smaller_than_bl", hwcfg=0x1),
    case("suspend_fails", "SUSPEND"),
    case("reset_fails", "RESET"),
    case("halt_fails", "HALT"),
    case("resume_fails", "RESUME"),
]

HEADERS = '''#include "gpu/sec2/kernel_sec2.h"
#include "rmflcnbl.h"
#include "rmgspseq.h"
#include "published/turing/tu102/dev_falcon_v4.h"
#include "published/turing/tu102/dev_fbif_v4.h"'''

STATE = f"""static RM_FLCN_BL_DESC blDesc;
static NvU8 blImg[{BL_IMAGE_BYTES}];
static NV_STATUS getBl(const RM_FLCN_BL_DESC **ppDesc, const NvU8 **ppImg)
{{
    *ppDesc = &blDesc;
    *ppImg = blImg;
    return NV_OK;
}}"""

MACROS = r"""#undef NV_ASSERT_FAILED
#define NV_ASSERT_FAILED(m) do { } while (0)
#undef NV_ASSERT_OR_RETURN
#define NV_ASSERT_OR_RETURN(c, s) do { if (!(c)) return (s); } while (0)
#undef kflcnMaskImemAddr_HAL
#define kflcnMaskImemAddr_HAL(g, f, a) kflcnMaskImemAddr_TU102(g, f, a)
#undef kflcnMaskDmemAddr_HAL
#define kflcnMaskDmemAddr_HAL(g, f, a) kflcnMaskDmemAddr_TU102(g, f, a)
#undef ksec2GetGenericBlUcode_HAL
#define ksec2GetGenericBlUcode_HAL(g, s, d, i) getBl(d, i)
#undef GPU_GET_KERNEL_SEC2
#define GPU_GET_KERNEL_SEC2(g) ((KernelSec2 *)&flcn)"""

MAIN = f"""    static GspLoadExecGenericBootloaderParams p;
    NV_STATUS s;
    unsigned i;
    flcn.registerBase = 0x110000;
    flcn.fbifBase = 0x110600;
    for (i = 0; i < sizeof(blImg); i++) blImg[i] = (NvU8)(i * 29 + 11);
    blDesc.blStartTag = {BL_START_TAG:#x};
"""


def c_case(name, params, fail):
    ctx, size, space, cache, hwcfg, cfg, code = params
    cfg_idx = (0x600 + 4 * ctx) // 4
    pre = f"regFile[{cfg_idx}] = {cfg:#x}u; " if ctx < 8 else ""
    return (f'    memset(regFile, 0, sizeof(regFile)); regFile[0x624 / 4] = 0x5a5a5a5a; regFile[0x108 / 4] = {hwcfg:#x}u; '
            f'{pre}memset(&p, 0, sizeof(p)); '
            f'for (i = 0; i < sizeof(p.dmemDesc); i++) ((NvU8 *)&p.dmemDesc)[i] = (NvU8)(i * 7 + 3); '
            f'p.dmemDesc.ctxDma = {ctx}; p.dmemDescSize = {size:#x}; p.addrSpace = {space}; '
            f'p.cpuCacheAttrib = {cache}; blDesc.blImgHeader.blCodeSize = {code:#x}; failStep = "{fail}"; '
            f'printf("case {name}\\n"); s = kgspLoadAndExecuteGenericBootloader_TU102(NULL, NULL, &p); '
            'printf("-> %u\\n", (unsigned)s);')


def record(root: Path) -> str:
    rm = root / "src/nvidia"
    src = (rm / "src/kernel/gpu/gsp/arch/turing/kernel_gsp_falcon_tu102.c").read_text()
    flcn = (rm / "src/kernel/gpu/falcon/arch/turing/kernel_falcon_tu102.c").read_text()
    funcs = [function(flcn, n) for n in ("kflcnDisableCtxReq_TU102", "kflcnMaskImemAddr_TU102",
                                         "kflcnMaskDmemAddr_TU102")]
    funcs += [function(src, n) for n in ("s_dmemCopyTo_TU102", "s_imemCopyTo_TU102", "s_setupLoaderAperture",
                                        "s_setupLoader", "kgspLoadAndExecuteGenericBootloader_TU102")]
    text = harness(root, {"HEADERS": HEADERS, "STATE": STATE, "MACROS": MACROS, "FUNCS": "\n\n".join(funcs),
                                 "MAIN": MAIN + "\n".join(c_case(*c) for c in CASES)})
    return run(root, text, "genbl_ref")


def render(trace: str, version: str) -> str:
    lines = [
        header("oracle_gmc_generic_bl.py", version, "kernel_gsp_falcon_tu102.c, kernel_falcon_tu102.c"),
        f"/// The stand-in bootloader: {BL_IMAGE_BYTES:#x} bytes `(i * 29 + 11) & 0xff`, start tag {BL_START_TAG:#x}.",
        f"pub(super) const BL_IMAGE_BYTES: usize = {BL_IMAGE_BYTES:#x};",
        f"pub(super) const BL_START_TAG: u32 = {BL_START_TAG:#x};",
        "/// (name, [ctxDma, dmemDescSize, addrSpace, cpuCacheAttrib, HWCFG, TRANSCFG(ctxDma) before, BL code size],",
        "/// failing step); the descriptor's bytes are `(i * 7 + 3) & 0xff` with ctxDma at 0x20",
        "#[rustfmt::skip]",
        "pub(super) const CASES: &[(&str, [u32; 7], &str)] = &[",
        *[f'    ("{n}", [{", ".join(hex(v) for v in p)}], "{f}"),' for n, p, f in CASES],
        "];",
        *trace_lines(trace),
    ]
    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", required=True)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--out", default=str(VECTORS))
    args = ap.parse_args()
    root, out = Path(args.root).resolve(), Path(args.out)
    if not (root / "version.mk").is_file():
        print(f"{root}: not a checkout of open-gpu-kernel-modules")
        return 2
    text = render(record(root), tree_version(root))
    if args.check:
        # read_text() turns the CRLF of a Windows checkout into LF
        same = out.is_file() and out.read_text(encoding="utf-8") == text
        print("generic bootloader vectors: " + ("up to date" if same else "DIFFER"))
        return 0 if same else 1
    out.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
