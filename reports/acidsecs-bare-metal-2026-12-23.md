# Bare-metal report: RTX 4060, RTX 3050 6 GB and RTX PRO 4000 Blackwell in one PC (23 December 2026)

Reported by Soroosh Hedayat (GitHub: AcidSecs), VectorNine Systems Inc. and Acid Secs Productions Inc. The code and this report were written with Claude. Work is still in progress. The report before this one is from [21 December](acidsecs-bare-metal-ad107-ga107-gb203-2026-12-21.md).

**There is a newer report from [24 December](acidsecs-bare-metal-2026-12-24.md).**

## In short

All three cards run nvdriver-windows in one PC at the same time. Round 2735 (16:15 to 16:29, Toronto time) ran exactly these commits: 135 tests, 134 of them good.

| Card | Branch | Tested commit |
|---|---|---|
| RTX PRO 4000 Blackwell (GB203) | `gb203-merge-main` | `edf8fdf` |
| RTX 4060 (AD107) and RTX 3050 6 GB (GA107) | `ga107-ad107-experiment` | `f3ebf24` |

The one that is not good compares the answers of NVAPI with stock: 102 are the same and 9 differ, because questions about performance states are not answered yet.

- **Works on all three cards:** `nvidia-smi`, CUDA, OptiX, Vulkan, OpenGL, Direct3D 11, Direct3D 12 with ray tracing, output in a window, video decoding and encoding, `nvidia-smi` and CUDA in WSL 2, and Blender. OpenCL and llama.cpp ran in round 2727.
- **New since round 2726:** programs share a card without waiting for each other's long CUDA kernels. A killed program gives the card back after 3 to 6 ms, before it took 2 to 4 s. NVENC takes Direct3D 11 textures on the RTX 4060 and the RTX 3050. 1,746 programs ran on all three cards at once in 26 minutes, and none failed.
- **Speed:** CUDA computing and copying are within 4 % of the stock driver. Blender and llama.cpp run about as fast as with stock.
- **Still open:** no picture on a monitor that is plugged into one of these cards, no sleep, and opening a Vulkan device takes longer than with stock. No game was tested. The full list is [below](#still-open).

## Test PC

| | |
|---|---|
| Windows | 11 Pro Insider, build 26320.10270, no virtual machine, test signing on |
| Processor and board | Core i9-14900K, ASUS TUF GAMING Z790-PLUS WIFI |
| RTX 4060 8 GB (AD107) | `10de:2882`, PCIe 4.0 x8 |
| RTX 3050 6 GB (GA107) | `10de:2584`, PCIe 4.0 x4 (OCuLink) |
| RTX PRO 4000 Blackwell 24 GB (GB203) | `10de:2c34`, PCIe 5.0 x8 |
| Monitors | only on the Intel UHD Graphics 770 |
| Windows GPU watchdog | off (`TdrLevel` 0) |
| Stock driver, also the source of the user-mode files | NVIDIA 621.47 (32.0.16.2147) |

## What was tested

Everything in this table passes on all three cards in round 2735, `[H]`. A number in brackets names another round.

| Area | Checked |
|---|---|
| Start and stop | Each card is OK in Windows while the other two run as well. After the change back to stock no driver file stays in memory (a) |
| `nvidia-smi` and NVML | Clock, temperature, power and memory in use of each card (b). `nvidia-smi` 200 times in a row, and 1,000 times with the older commits `7fafae5` and `cc4b24b`. NVML opened and closed 1500 times in one program |
| CUDA | 256 MiB copied to the card and back, every byte compared. A compute kernel. 120 % of the video memory filled, every number checked (2727) |
| Programs share a card | Small CUDA and Direct3D 11 jobs of other programs while one program runs a CUDA kernel of about one second (numbers below) |
| Killed programs | Six programs killed in the middle of a CUDA kernel of 30 s, then a normal one. With `dccb862` and `7d0d0f8` the card is free again after 3.2 to 3.6 ms (RTX 4060), 4.3 to 5.6 ms (RTX 3050) and 4.0 ms (RTX PRO 4000 Blackwell) |
| OptiX | A small program builds a structure for ray tracing. Blender 5.3 renders with Cycles and OptiX |
| Vulkan | Every memory type. Depth and stencil in D16, D24S8, D32, D32S8 and S8. Jobs on the graphics, compute and transfer queue. A structure for ray tracing. Windows with fifo, mailbox and immediate (c) |
| OpenGL | Our own small program: triangles, a texture, samples, a compute shader, buffers and 30 pictures in a window, all seen. The pictures have the same MD5 as with stock |
| Direct3D 11 | 3000 triangles, and D16, D24S8, D32 and D32S8 with and without 4x MSAA: the same pictures as from the Intel GPU. Shared textures up to 4096 x 4096. Windows by copy and by flip (c). Pictures beyond the video memory (2727) |
| Direct3D 12 | Windows (c). Queues of every type, opened only. 3,000 command lists in one call on the direct, compute and copy queue. Ray tracing with ray queries and with a pipeline, every ray checked. Buffers with ranges that have no memory |
| Video decoding | H.264, HEVC and AV1 through Direct3D 11, Direct3D 12 and Vulkan, compared with the CPU decoder |
| Video encoding | NVENC through ffmpeg, and from Direct3D 11 textures, which is the way OBS uses it: H.264, HEVC and AV1. Every stream has the same MD5 as with stock on the same card. The RTX 3050 has no AV1 encoder. OBS itself was not started |
| WSL 2 | `nvidia-smi` lists all three cards. A CUDA program, every number checked |
| Blender with EEVEE | Run by hand on each card: RTX 4060 and RTX 3050 with the driver code of `1beb9f9`, RTX PRO 4000 Blackwell with `b2a2a04` |
| All three cards at once | 1,746 programs from 14:34 to 15:00, by hand in round 2730. None failed |
| Stock next to our driver | The RTX 4060 and the RTX 3050 start with the stock driver while the RTX PRO 4000 Blackwell runs ours. `nvidia-smi` then lists only the two stock cards. CUDA lists all three, but no CUDA job was run in that state (2726) |

(a) Read from the list of loaded kernel files at 16:31, with Windows running since 06:22. No file of rounds 2719 to 2735 was left. 12 files of rounds 2713 to 2718 still are. Olifff tested the same fix on an RTX 4090 in a virtual machine: 10 of 10 disable and enable cycles, 0 of 10 before (pull request #87).

(b) The RTX 4060 gives no power reading, with the stock driver neither. 3 of 183 values of NVML differ from stock on each card: the mode and the version of the GSP firmware, because stock does not use GSP-RM here, and the reserved memory (always 420 MiB; stock 232 on the RTX 4060, 142 on the RTX 3050 and 452 on the RTX PRO 4000 Blackwell).

(c) 12 pictures each, read back from the screen of the Intel GPU. All 12 were seen. With Direct3D 11 by copy it was 11, and the test asks for 10.

## Numbers

Round 2735 next to the stock driver on the same PC (measured the same day, 06:36 to 06:37, `[O]`). One run each, so differences of a few percent mean nothing.

| | RTX 4060 | stock | RTX 3050 6 GB | stock | RTX PRO 4000 Blackwell | stock |
|---|---|---|---|---|---|---|
| CUDA, FP32 multiply-add, TFLOP/s | 15.93 | 15.67 | 8.71 | 8.74 | 41.77 | 41.82 |
| the same after 2 s of load | 15.27 | 15.43 | 8.70 | 8.64 | 41.48 | 41.49 |
| CUDA, copy inside video memory, GB/s | 125.42 | 125.38 | 76.49 | 76.51 | 275.59 | 275.63 |
| CUDA, copy to the card, pinned memory, GB/s | 12.58 | 12.67 | 6.62 | 6.64 | 25.93 | 26.94 |
| CUDA, copy to the card, ordinary memory, GB/s | 8.65 | 8.63 | 5.18 | 5.23 | 11.78 | 11.90 |
| CUDA, one small job until it is done, us | 14.52 | 25.58 | 17.36 | 35.03 | 18.16 | 28.84 |
| CUDA, small jobs in a row, us each | 2.18 | 2.40 | 3.29 | 2.80 | 3.02 | 3.61 |
| CUDA, make a context, ms | 56.55 | 81.19 | 73.87 | 74.89 | 89.19 | 63.12 |
| CUDA, end a context, ms | 29.84 | 27.10 | 30.47 | 24.23 | 42.35 | 23.21 |
| Vulkan, open, use and close a device, ms | 45.0 | 32.5 | 58.9 | 36.4 | 88.2 | 41.9 |
| Vulkan, empty graphics job until the program sees it done, median, us | 29.8 | 51.2 | 43.7 | 68.4 | 29.6 | 48.8 |
| Vulkan, empty compute job, median, us | 37.1 | 52.6 | 52.2 | 76.1 | 33.9 | 48.8 |
| Vulkan, empty transfer job, median, us | 26.3 | 38.0 | 38.6 | 57.5 | 25.4 | 41.6 |
| Vulkan, chain over three queues, median, us | 75.5 | 120.7 | 107.7 | 171.6 | 82.2 | 118.7 |
| Vulkan, copy of 345 KiB to the card and back, us | 97 | 156 | 194 | 235 | 165 | 131 |
| Vulkan, video memory (heap 0), MiB | 7828 | 7956 | 5792 | 6002 | 23808 | 24015 |

### Programs share a card

The longest wait of small jobs of other programs while one program runs a CUDA kernel of about one second, in ms. "Before" is round 2733, "now" is round 2735, and stock was measured the same day.

| | RTX 4060: before | now | stock | RTX 3050 6 GB: before | now | stock | RTX PRO 4000 Blackwell: before | now | stock |
|---|---|---|---|---|---|---|---|---|---|
| CUDA | 745.0 | 1.3 | 27.6 | 1097.7 | 1.4 | 27.8 | 898.9 | 1.3 | 25.9 |
| Direct3D 11 | 745.1 | 1.3 | 2.3 | 1099.0 | 2.1 | 1.2 | 902.1 | 1.3 | 0.8 |

### Programs on both drivers

OptiX is from round 2735. EEVEE was run by hand as a normal user, because a Vulkan program that runs as administrator ignores the setting that chooses the card. The other rows are from round 2727, next to the stock run of round 2720.

| | RTX 4060 | stock | RTX 3050 6 GB | stock | RTX PRO 4000 Blackwell | stock |
|---|---|---|---|---|---|---|
| Blender 5.3, Cycles with OptiX, second picture, s | 4.84 | 5.15 | 13.13 | 12.95 | 2.80 | 2.91 |
| Blender 5.3, EEVEE, second picture, s | 0.88 | 0.87 | 1.38 | 1.30 to 1.37 | 0.62 | 0.63 |
| Blender 5.3, Cycles with CUDA, second picture, s | 7.94 | 8.12 | 19.41 | 19.58 | 4.67 | 4.71 |
| llama.cpp, qwen2 1.5B Q4_K Medium, reading (pp512), tokens/s | 10879.20 | 11075.03 | 5259.41 | 5223.70 | 23004.15 | 23244.28 |
| the same, writing (tg128), tokens/s | 197.53 | 196.19 | 120.31 | 119.95 | 401.16 | 397.06 |
| OpenCL, 20 runs of a program, ms | 12.7 | 12.8 | 21.0 | 21.1 | 6.0 | 6.0 |
| Direct3D 11, picture of 3000 triangles at 1024 x 1024, ms | 0.051 | 0.051 | 0.143 | 0.139 | 0.030 | 0.029 |
| Direct3D 11, colour and depth with 4x MSAA, Gpixel/s | 131.1 | 130.7 | 56.3 | 55.9 | 225.8 | 225.6 |
| CUDA in WSL 2, 20 runs of a program, ms | 24.6 | 24.5 | 54.7 | 54.6 | 10.4 | 10.6 |

By hand on 23 December:

- llama.cpp with one model spread over all three cards: 9,119 tokens/s reading and 153 writing, stock 9,174 and 159.
- PyTorch 2.14: after a training run, the weights are bit for bit the same as with stock.

### Tensor cores

Matrix products with the evaluator of [nv-uefi-unlocker](https://github.com/physicsdolphin/nv-uefi-unlocker). The RTX PRO 4000 Blackwell reaches 0.94 (BF16), 0.95 (TF32) and 0.97 (FP8) of the full rate of its units, so it is not limited. The RTX 4060 and the RTX 3050 reach 0.49 to 0.50, the same limit as with the stock driver.

Our driver is within about 2 % of stock in all formats on all three cards. For FP16 matrices with FP16 sums that is 51.4 TFLOP/s on the RTX 4060 (stock 51.1), 22.7 on the RTX 3050 (23.0) and 95.4 on the RTX PRO 4000 Blackwell (95.5).

## Still open

- No picture on a monitor that is plugged into one of these cards.
- No sleep and no hibernation in these commits. The code for sleep is being written.
- Opening, using and closing a Vulkan device takes longer than with stock: 45 ms on the RTX 4060 (stock 33 to 36), 59 ms on the RTX 3050 (36 to 37) and 88 ms on the RTX PRO 4000 Blackwell (42 to 43). For the last one we think that the reason is this: NVIDIA's own library asks for two and three extra channels for its two compute contexts, and each one costs the GSP firmware 2 to 3 ms. Stock does not use the GSP firmware on this card.
- On the RTX PRO 4000 Blackwell, making and ending a CUDA context takes longer than with stock, too.
- A running job is not interrupted for another program. Up to four programs with CUDA get a node each, so they do not have to wait for that. A fifth one at the same time, and long shaders on the 3D node, still make others wait.
- The watchdog of Windows is off on this PC. With it on, Olifff saw on an RTX 4090 that CUDA kernels of more than about 3 s were reset. `80c234e` is meant to fix that, but it has not run with the watchdog on yet.
- A reset after a hang was never tested on purpose on these three cards, and the newer code for it (`539c4a5`, `79fea0e`, `80c234e`) has not been needed on them yet. Olifff tested a hang on an RTX 4090 in a virtual machine, the last time with `7bb66cf`: the card came back after about 4 s (pull request #87).
- NVAPI does not answer `NvAPI_GPU_GetDynamicPstatesInfoEx` and `NvAPI_GPU_GetPstates20` yet.
- With the stock driver on some cards and ours on others, `nvidia-smi` lists only the stock cards.
- Each card needs its own copy of the driver file and its own service, because the RTX 4060 and RTX 3050 path keeps its state per file.
- Not tested: games, OBS itself, and runs of more than 26 minutes. Direct3D 9 could not be tested: without a monitor on the card, `CreateDeviceEx` fails with the stock driver, too.

## Test rounds

A round installs one package for all three cards, starts them, runs a fixed list of tests and puts the stock driver back. All rounds ran on 23 December between 06:28 and 16:29. Round 2725 is left out, because one build in its package was the wrong one, and round 2732, because it was only for measurements.

`gb203-merge-main` is the author's `main` of 23 December (`a07c3cd`) with the pull requests #137 and #145 and our own commits. Up to round 2724 it had an older `main`. `ga107-ad107-experiment` is built on pull request #87.

| Round | `gb203-merge-main` | `ga107-ad107-experiment` | Result |
|---|---|---|---|
| 2713 | `712fc37` | `b46a16a` | All cards start. `nvidia-smi` and CUDA find no driver. Vulkan D16 and D24S8 are wrong on the 4060 and the 3050. Vulkan windows fail. |
| 2714 | between the two | between the two | The 4060 and the 3050 end in "restart needed" and are not tested. |
| 2715 and 2716 | `4af6408`, `f3f5b00` | `cd3ea72`, `af62a6f` | Everything passes except Vulkan windows. |
| 2717 and 2718 | `1591414`, `416332a` | `73aa05d`, `2548367` | Everything passes. |
| 2719 | `6a6f9e9` | `77900b1` | Everything passes, with new tests for 4x MSAA and Direct3D 12 queues. |
| 2720 | `6a6f9e9` | `77900b1` | More programs. New failures: Blender with OptiX and with EEVEE, `nvidia-smi` in WSL 2, H.264 through Direct3D 11 on the PRO 4000, and killed programs that keep the card busy. |
| 2721 | `3357766` | `7bb66cf` | The last two are fixed. A new test for ranges without memory fails on the 4060 and the 3050. |
| 2722 | `10068eb` | `f3ce8ad` | Stopped early by a fault in our own test program, not in the driver. By hand, EEVEE, `nvidia-smi` in WSL 2 and ranges without memory work. |
| 2723 | `4cfeaf3` | `1043cce` | Everything passes except OptiX and NVML opened 1500 times. |
| 2724 | `b2a2a04` | `96205e3` | Everything passes. |
| 2726 | `e4afb24` | `1beb9f9` | Everything passes, with new tests for encoding. The stock driver starts at once on the 4060 and the 3050. |
| 2727 | `e4afb24` | `1beb9f9` | The same builds with the longer programs of round 2720. Everything passes (89 tests). |
| 2728 and 2729 | later commits | later commits | Everything passes (119 tests each). |
| 2730 | `9d5dd28` | later commits | New tests: 3,000 command lists in one call, which pass, and the answers of NVAPI, of which 30 of 111 differ from stock. The long run by hand. |
| 2731 | `9d5dd28` | `80c234e` | The same result (123 tests, without WSL 2). New: NVENC with Direct3D 11 textures. |
| 2733 | later commits | `80c234e` and pull request #2 of FrcJules | The same result (135 tests), with OpenGL and the sharing of a card as new tests. The pull request changes nothing on the 4060 and the 3050. It is not merged, because FrcJules wants to wait for a run on a real Turing card. |
| 2734 | later commits | later commits | The same result (135 tests). 9 of 111 answers of NVAPI differ. |
| 2735 | `edf8fdf` | `f3ebf24` | The same result (135 tests). |

## What was wrong

| Seen | Cause | Commits |
|---|---|---|
| While one program ran a CUDA kernel of one second, the small jobs of all other programs on the card waited for it (up to round 2733) | Windows takes a node away from a program only between two jobs, and all CUDA contexts were on the 3D node. The stock driver has a node "Cuda" for them. Now there are four, and each program gets another one | `f3ebf24`, `edf8fdf` |
| A killed program gave the card back only after 2 to 4 s | The streams of CUDA ask that their compute shaders can be interrupted. Our driver did not pass that on, so the program went only when GSP-RM had reset the engine | `dccb862`, `7d0d0f8` |
| With the watchdog of Windows on, a CUDA kernel of more than about 3 s was reset. Olifff found that on an RTX 4090 (pull request #87) | The driver did not say that it can reset one engine alone, so Windows did not ask it whether the engine still works | `80c234e` |
| Programs with long lists of entries hung now and then on the RTX 4060 and the RTX 3050, for example 3 of 246 runs of a Direct3D 11 test on the RTX 4060 | The driver read at most 256 entries of the first list of a job and 8 of the second one. The rest was lost | `8506a5d` |
| NVENC gave up with "out of memory" when it got Direct3D 11 textures (RTX 4060 and RTX 3050) | The driver did not say that the processor may see the memory that NVENC brings, so Windows refused to lock it | `4cc4374` |
| Tuning and monitoring tools found no card through NVAPI | NVAPI puts a longer header in front of the parameters of its allocations, and the driver read them in the wrong place. Some answers were missing, too | `2fa33cc`, `9d5dd28`, `e41f73e`, `8f02592` |
| OptiX did not start on any card (up to round 2723) | OptiX finds `nvrtum64.dll` and `nvgpucomp64.dll` through the registry value `DriverSupportModules`. Our package did not name them there. When it did, the value of the driver before stayed, because the INF wrote it with the flag that keeps an existing value | `3be5f39`, `b2a2a04` |
| On the RTX 4060 OptiX waited for itself. The RTX 3050 has the same code | A CUDA job can name the entries of up to eight channels, one list for each. Our driver kept the lists per context and not per channel | `d507dca` |
| Blender with EEVEE crashed, and OptiX could not make its context (up to round 2721) | `nvrtum64.dll` wants an address from the driver for its programs on the GPU. Ours was 0 | `a8fb3a3`, `10068eb` |
| The stock driver did not start on the RTX 4060 and the RTX 3050 while the RTX PRO 4000 Blackwell ran ours (`CM_PROB_FAILED_DRIVER_ENTRY`, up to round 2724) | The stock driver makes a control device with a fixed name and gives up when the name is taken. Ours had taken it. Now ours have names of their own | `e4afb24`, `a5a1093` |
| Vulkan windows stayed empty, or `vkQueuePresentKHR` returned -4 (up to round 2716) | The private data of the adapter named Windows version 0. `nvoglv64.dll` then describes a shared texture in an old layout, and Direct3D 12 refuses the copy into the window | `1591414`, `73aa05d` |
| Opening, using and closing a Vulkan device took 102 ms on the RTX 4060 and 126 ms on the RTX 3050 (round 2723) | Every context got seven more channels, but only the stream contexts of CUDA ask for them. And closing a channel took up to 45 requests, now it takes one | `96205e3` |
| The same took 248 ms on the RTX PRO 4000 Blackwell (round 2715) | The images of a graphics context were cleared word by word through an uncached window | `0759789` |
| A program that opens NVML again and again filled the table of clients, and `nvidia-smi` then failed (RM status `0x1a`). The author's issue #133 describes the same message | NVML leaves one client behind each time, until its program ends. Stock has no small limit, our table had 128 places. Now it has 1024, and a program that holds more than half of them gives up its own longest unused client | `4cfeaf3`, `1043cce`, `b2a2a04`, `96205e3` |
| `nvidia-smi` in WSL 2 could not open the cards (up to round 2721) | NVML asks for the id of a GPU with a place for its name. In WSL 2 that place is empty, and the driver refused the question | `a8fb3a3`, `10068eb` |
| `nvidia-smi` showed a wrong PCIe width and BIOS version on the RTX PRO 4000 Blackwell | Fixed numbers and guesses instead of answers from the card | `8792b7a`, `d67d7e7` |
| `nvidia-smi` and CUDA found no driver (round 2713) | The package for WSL 2 has `nvlddmkm.sys` in the name of the driver file. NVIDIA's loaders then look for the real libraries in the folder of that file | `fb228c8` |
| A Direct3D 12 buffer with ranges that have no memory ended with a removed device on the RTX 4060 and the RTX 3050 | The page tables had an invalid entry for ranges that have to read as zero. FrcJules found the cause and wrote the fix ([pull request #1](https://github.com/AcidSecs/nvdriver-windows/pull/1) of this fork) | `631e7a7`, merged with `f3ce8ad` |
| A program that was killed in the middle of a CUDA kernel kept the card until the kernel was done (round 2720) | The sign by which the driver noticed the end of a program comes only after Windows has taken its graphics down, and that waits for the job | `7bb66cf`, `3357766` |
| After every change of the driver, its files for the RTX 4060 and the RTX 3050 stayed in memory (up to round 2718) | A thread ended itself with `PsTerminateSystemThread` and did not return, so Windows kept a reference to the driver. Olifff found it with a debugger on an RTX 4090 (pull request #87) | `48d0c44`, `fc2280a` |
| Direct3D 11 programs crashed in their first video decoder on the RTX PRO 4000 Blackwell | Two answers of the driver about where a node keeps its entries for the host did not fit together | `3357766` |
| Direct3D 12 refused video queues on the RTX PRO 4000 Blackwell | For a video queue the user-mode driver also makes a context for a 3D node with high priority. That role was not in the node table | `001347a` |
| Vulkan D16 and D24S8 were wrong on the RTX 4060 and the RTX 3050 (round 2713) | Rows in the wrong order in the table of page kinds | `00459a0` |
| Direct3D 11 depth buffers other than D32 stopped the channel on the RTX 4060 | Every page had the kind for "generic memory" | `68d686f` |
| Short Vulkan jobs on an idle RTX 4060 took 515 to 770 us in the first 400 ms | GSP-RM raises the clocks only when it notices the load. Now the driver asks for them with the first job | `712fc37`, `b46a16a` |
| Direct3D 11 windows by copy stayed empty | `DxgkDdiPresent` did nothing | `bc42c9d`, `caa6978` |

## Build and install

The repository describes building and installing: [README, option C](../README.md#option-c--build--install-from-source), [a test-signed package without Administrator](../CONTRIBUTING.md#building-a-test-signed-package-without-administrator) and `tools/install_driver.ps1 -Uninstall` for the way back. For these cards:

1. Install the complete stock driver 621.47 first. Its user-mode files stay in use.
2. RTX PRO 4000 Blackwell: branch `gb203-merge-main`. Run `tools/stage_gsp_firmware.py` once for the firmware files.
3. RTX 4060 and RTX 3050: branch `ga107-ad107-experiment`. Copy `gsp_ga10x.bin` and `ucodes_ga10x.bin` from NVIDIA's Linux package 620.85.02 to `C:\Windows\System32\drivers\nvdriver_fw\nvidia\620.85.02\`.
4. The RTX 4060 also needs `bootloader-580.bin`, `booter_load-580.bin`, `booter_unload-580.bin` and `scrubber-580.bin` in `C:\Windows\System32\drivers\nvdriver_fw\nvidia\ad102\gsp\`. `tools/extract_gsp_boot_ucode.py --chip ad102` of [nvdriver/nvdriver](https://github.com/nvdriver/nvdriver) makes them from NVIDIA's open kernel modules 580.x. For the RTX 3050 these parts are built into the driver.

Our own package for all three cards comes from a local script that is not in a branch.
