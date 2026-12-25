# Bare-metal report: RTX 4060, RTX 3050 6 GB and RTX PRO 4000 Blackwell in one PC (24 December 2026)

Reported by Soroosh Hedayat (GitHub: AcidSecs), VectorNine Systems Inc. and Acid Secs Productions Inc. The code and this report were written with Claude. Work is still in progress. The report before this one is from [23 December](acidsecs-bare-metal-2026-12-23.md). It describes the PC, and how to build and install.

## In short

All three cards run nvdriver-windows in one PC at the same time. The newest round, 2778 (19:08 to 19:25, Toronto time), ran exactly these commits: 149 tests, all of them good.

| Card | Branch | Tested commit |
|---|---|---|
| RTX PRO 4000 Blackwell (GB203) | `gb203-merge-main` | `1a373b7` |
| RTX 4060 (AD107) and RTX 3050 6 GB (GA107), on one driver file | `turing-merged` | `01b2fda` |

`turing-merged` is `ga107-ad107-experiment` (`a1f272b`) together with the Turing work of FrcJules (`7fc98b6`). With it he runs a real RTX 2060 SUPER on his own PC; his results are in [pull request 2](https://github.com/AcidSecs/nvdriver-windows/pull/2) of this fork. The games, the resets and the hangs below were measured with the commits before (`f7db79e` and `87d0b24`).

- **Quake II RTX runs as fast as on the stock driver** on all three cards ([numbers](#games)).
- **Ten long CUDA programs at once on each card**, 30 in all, with the usual watchdog of Windows (2 seconds): none is lost.
- **A card that hangs comes back by itself.** With an endless Vulkan shader, Windows resets the card after 5 to 6 seconds, and the next program works.
- **The capability sweep of the author** (`tools/capsweep`, 148 checks): on each of the three cards one check differs from the stock driver, hardware scheduling.
- **Long run:** 75 minutes of CUDA and Direct3D 12 programs on all three cards at once. 67,995 programs ran, and none failed. The memory of the driver was the same at the end as at the start (13.3 MB).
- **Many programs:** 96 CUDA programs at the same time work on each card, as with stock. Before it was 41 on the RTX 4060 and the RTX 3050 and 42 on the RTX PRO 4000 Blackwell. All 96 have their first answer after 4.2 to 6.5 s, depending on the card (stock 10.1 to 12.7 s).
- **Memory for programs:** 7894 MiB (stock 7956) on the RTX 4060, 5872 MiB (6002) on the RTX 3050 and 24066 MiB (24015) on the RTX PRO 4000 Blackwell.
- **Language models** with Ollama give the same texts as with stock, at the same speed. A model with 34 billion parameters, spread over all three cards, makes 13.0 tokens a second (stock 8.8 to 10.3).
- **Microsoft Edge** draws WebGL and WebGPU pictures right on all three cards.
- **One driver file runs several cards.** The RTX 4060 and the RTX 3050 share one now. While Windows took the RTX 4060 off that file, 105 CUDA programs in a row ran on the RTX 3050, and none failed.
- **Every RTX 30, 40 and 50 card gets its own values.** The driver asks the firmware for them. Before, it had a table for each board.
- **A reset of a whole card** in the middle of the work, twice on each card: the programs end with an error after 0.1 to 0.3 s, and new ones work at once.
- **RTX 4090:** Olifff tested `87d0b24` in a virtual machine. Ten long CUDA programs at once all finish there too, and Quake II RTX runs at 97 % of the stock speed. Programs next to a job that hangs on purpose can still be lost ([his report](https://github.com/nvdriver/nvdriver-windows/pull/87#issuecomment-8050626062)).
- **For the main project:** pull requests [184](https://github.com/nvdriver/nvdriver-windows/pull/184), [185](https://github.com/nvdriver/nvdriver-windows/pull/185), [186](https://github.com/nvdriver/nvdriver-windows/pull/186) and [187](https://github.com/nvdriver/nvdriver-windows/pull/187) bring the first four improvements from these branches to `main`. The reviewer has approved them. They are not merged yet.
- **Still open:** no picture on a monitor that is plugged into one of these cards, no sleep in the public commits, and no hardware scheduling. The full list is [below](#still-open).

Thank you to everybody who tests, reads and writes with us: Olifff (RTX 4090), FrcJules (Turing), matiasblancor (RTX 3050 8 GB), onepercentlows (RTX 3060 Ti), Dibiscus, whose pull request #87 is the base of our second branch, and ehartford, the author.

## Long kernels, and kernels that go wrong

By hand in rounds 2751 and 2752. The RTX 3050 ran a test build in round 2751, with buffers as large as on an RTX 4090 (32 MiB for the stopped shaders of each CUDA program), because Olifff had found that there was no room for them on such a card.

| | RTX 4060 | RTX 3050 6 GB with the sizes of an RTX 4090 | RTX PRO 4000 Blackwell |
|---|---|---|---|
| One CUDA kernel of 30 s | 30.00 s | 30.01 s | 29.99 s |
| A program killed one second into it, three times | gone after 22 to 23 ms | gone after 25 to 32 ms | gone after 30 to 32 ms |
| Short CUDA programs beside a kernel of 30 s | 148, none failed, 0.26 s at most | 133, none failed, 0.33 s at most | 142, none failed, 0.27 s at most |
| 12 CUDA programs at once with kernels that fill the whole card, Direct3D 12 programs beside them | every result right | every result right | every result right |

The last row was made in round 2751. Its programs keep 44 numbers for each of 37,000 to 143,000 threads in registers and shared memory, and the card stops them again and again for the others.
In the evening before, a kernel of 90 s ran for 90 s on all three cards.

| A CUDA kernel that | gives error | after |
|---|---|---|
| fails an `assert` | 710 | 200 ms |
| runs into `trap` | 719 | 200 ms |
| reads or writes a bad address, address 0 included | 700 | 200 ms |

The errors are those of the stock driver. A program that lost its work in a reset gets an error, too. Before, some of these programs waited for ever.

### An RTX 4090 with the usual watchdog

Olifff ran `11c28fc` on an RTX 4090 and wrote about it in [pull request #87](https://github.com/nvdriver/nvdriver-windows/pull/87). Long kernels, programs that are killed and programs that share the card work there, with the 2 seconds that Windows gives a card by default. He also found a gap. With more than four CUDA programs that run long kernels at once, some lose their work. There are four nodes for CUDA, so the fifth program shares one. Windows then asks for the node, and the driver answered only when the node had no work left. After 2 seconds Windows resets the node.

We had not seen it, because the watchdog of this PC waits 15 minutes. Our 12 programs above say nothing about it.

The fix is public now (`1821623`, `6baac97`). When Windows asks for a node, the driver waits up to 8 ms, then takes the long kernels off the card, and Windows brings them back later. On the way off the card GSP-RM needs 0.24 ms, and 0.20 ms on the way back. This PC has the usual watchdog since this morning, and ten programs with kernels of 5 seconds ran on each of the three cards at the same time. All 30 came to their end, and none failed. It was not run on an RTX 4090 yet.

## Numbers

The middle of three runs with the commits `4d748a4` and `fcebbf3` (round 2756, until 03:44), next to the middle of three runs with the stock driver on the same PC in the same night (until 03:24, `[O]`).

| | RTX 4060 | stock | RTX 3050 6 GB | stock | RTX PRO 4000 Blackwell | stock |
|---|---|---|---|---|---|---|
| CUDA, FP32 multiply-add, TFLOP/s | 16.29 | 16.12 | 8.71 | 8.74 | 41.62 | 41.56 |
| the same after 2 s of load | 15.39 | 15.38 | 8.70 | 8.72 | 41.44 | 41.41 |
| CUDA, copy inside video memory, GB/s | 125.42 | 125.42 | 76.50 | 76.49 | 275.71 | 275.55 |
| CUDA, copy to the card, pinned memory, GB/s | 12.60 | 12.68 | 6.62 | 6.65 | 25.60 | 27.04 |
| CUDA, copy from the card, pinned memory, GB/s | 13.13 | 13.18 | 6.57 | 6.59 | 27.80 | 28.46 |
| CUDA, copy to the card, ordinary memory, GB/s | 8.73 | 8.67 | 5.21 | 5.21 | 12.35 | 12.07 |
| CUDA, one small job until it is done, us | 14.1 | 24.5 | 16.1 | 35.0 | 16.9 | 28.0 |
| CUDA, many small jobs in a row, us for each | 1.81 | 2.18 | 3.22 | 2.41 | 3.07 | 3.42 |
| CUDA, make a context, ms | 41 | 64 | 46 | 68 | 59 | 66 |
| CUDA, end a context, ms | 28 | 24 | 29 | 25 | 38 | 25 |
| CUDA, the whole measuring program, s | 4.99 | 5.15 | 6.84 | 6.95 | 4.07 | 4.18 |

Vulkan programs with many queues start and end slower than with stock. `3461cae` and `9072a1b` made that better. The middle of nine runs, rounds 2760 and 2762 against stock at 05:50:

| | RTX 4060 before, now | stock | RTX 3050 6 GB before, now | stock | RTX PRO 4000 Blackwell before, now | stock |
|---|---|---|---|---|---|---|
| Make a device with every queue of the card, ms | 199, 200 | 192 | 252, 255 | 207 | 491, 395 | 278 |
| End of that device, ms | 89, 84 | 62 | 101, 92 | 66 | 311, 207 | 168 |
| FFmpeg with `nlmeans_vulkan` at 1080p, one run in round 2763 (400 pictures on the RTX PRO 4000, 200 on the others), s | 17.65 | 17.67 | 27.69 | 27.75 | 15.0 | 14.4 |

From round 2752, one run each next to stock on 23 December, so differences of a few percent mean nothing:

| | RTX 4060 | stock | RTX 3050 6 GB | stock | RTX PRO 4000 Blackwell | stock |
|---|---|---|---|---|---|---|
| Vulkan, empty graphics job until the program sees it done, median, us | 28.5 | 51.2 | 41.9 | 68.4 | 31.0 | 48.8 |
| Vulkan, empty compute job, median, us | 36.2 | 52.6 | 53.3 | 76.1 | 36.8 | 48.8 |
| Vulkan, empty transfer job, median, us | 28.1 | 38.0 | 39.9 | 57.5 | 25.2 | 41.6 |
| Vulkan, chain over three queues, median, us | 83.6 | 120.7 | 101.3 | 171.6 | 80.3 | 118.7 |
| Direct3D 12, UPLOAD heap to video memory, GB/s | 12.7 | 12.7 | 6.6 | 6.6 | 27.2 | 27.3 |
| Longest wait of small CUDA jobs beside a CUDA kernel of about 1 s, ms | 1.6 | 27.6 | 1.4 | 27.8 | 1.3 | 25.9 |
| the same with Direct3D 11 jobs, ms | 1.3 | 2.3 | 1.4 | 1.2 | 1.3 | 0.8 |

## Games

Quake II RTX 1.8.1 plays its demo as fast as it can (`timedemo`), 1600x900 in a window, frames a second:

| Card | nvdriver | stock 621.47 |
|---|---|---|
| RTX PRO 4000 Blackwell | 228 | 227 |
| RTX 4060 | 123 | 121 |
| RTX 3050 | 58 | 58 |

In full screen, 3440x1440, the RTX PRO 4000 Blackwell makes 72 frames a second (stock 71). SuperTuxKart 1.5 runs too, on all three cards. The first run this morning was much slower: 130 frames on the RTX PRO 4000 Blackwell, and on the other two cards the game stopped while it was loading. There were three reasons, and they are the last three rows [below](#what-was-wrong).

## New since round 2735

- **Several cards on one driver file.** Everything that the driver kept once is kept for each card now, and every card has its own control device. The cards of one file have to be of one kind: Turing, Ampere and Ada, or Blackwell (`d4a189e`, `caac2d7`).
- **The firmware describes the card:** units, clocks, memory, temperature and power limits, and the engines for video (`f911283`, `2a69dd9`, `62d6b6e`, `27a9405`).
- **NVAPI and NVML.** All 111 answers of NVAPI that we compare are those of the stock driver now, performance states included. An administrator can set clocks, the power limit and the fans in tests, but this part is not public yet. `nvidia-smi` shows the reserved memory of the card, and Windows knows the highest speed of the fan.
- **DLSS (NGX) starts** on all three cards. No picture was calculated with it yet (`d201c64`, `1687968`).
- **The clocks rise with the first small CUDA kernel** (`a1ee7b0`, `080ccc7`). A card without work rests in P8, on a PCIe link of generation 1. The RTX PRO 4000 Blackwell then takes 4.8 to 4.9 W (stock 3.6 to 3.7 W).
- **Programs start faster.** The driver makes the address space of the next program ahead (`5d7a7a6`, `aff7c1c`). Threads that wait for GSP-RM are woken when it is free, and do not sleep for a clock tick any more (`8295a77`, `a966a56`).
- **More video memory for programs:** 266 MiB on the RTX PRO 4000 Blackwell, 66 on the RTX 4060 and 80 on the RTX 3050 (`4d748a4`, `fcebbf3`). On a Blackwell board GSP-RM now says which part belongs to whom. Valchan Chernomorski found where it says so. This was not run on a board with 32 GiB.
- **All channels of a program stop with one question** to GSP-RM (`4475a76`, `3461cae`), and a compute queue gets only the channels that its jobs use (`9072a1b`).
- **The author's `main` of 24 December** (#163 to #174) is in `gb203-merge-main` (`db0aa0f`). Most of the new channel code was in our branch in another form, and there we kept ours.

## Still open

- No picture on a monitor that is plugged into one of these cards.
- No sleep and no hibernation in the public commits. The code is written: all three cards sleep and wake up again while Windows runs. This PC has really slept with it this morning, and new programs worked afterwards. Programs that were open lost the card.
- No hardware-accelerated GPU scheduling. The author works on that.
- A long shader on the 3D node still makes the jobs of other programs on that node wait. CUDA kernels no longer do.
- A reset of one node that is asked for on purpose, while only short jobs run there, leaves the program of these jobs waiting until somebody ends it. We do not know yet whether the stock driver does the same.
- Reading at random in 2 GiB that came in blocks of 1 MiB takes four times as long as with stock on the RTX 4060. Our page tables are in the memory of the PC.
- Pinned copies are 1 to 5 % slower than with stock on the RTX PRO 4000 Blackwell, and many small CUDA jobs in a row are a third slower on the RTX 3050.
- FFmpeg 9.0 with Vulkan and HEVC sometimes decodes the first picture wrong on the RTX PRO 4000 Blackwell (18 of 190 runs, stock 0 of 82). This is a race in FFmpeg: it resets the video session in one decode queue and decodes the first picture in another one, and nothing says which goes first. It only shows on cards with two decoders. Newer sources of FFmpeg stay in one queue, and with `limit_queues=1` it did not come in 55 runs.
- With the stock driver on some cards and ours on others, `nvidia-smi` lists only the stock cards.
- Not tested: other games, OBS itself, and a picture with DLSS.

## Test rounds

A round installs one package for all three cards, starts them, runs a fixed list of tests and puts the stock driver back. The builds of these rounds also had some code that is not public yet, most of it for sleep.

| Round | `gb203-merge-main` | `ga107-ad107-experiment` | Result |
|---|---|---|---|
| 2736 to 2739 | earlier commits | earlier commits | Sleep: each card on its own, first during its start and then while Windows runs. |
| 2740 and 2741 | `59985e5` | `50b6df0` | Everything passes (135 and 136 tests), except the comparison with the answers of NVAPI: 6 of 111 differ. |
| 2742 to 2745 | up to `7664d58` | up to `2a69dd9` | New tests: the capability sweep, NVAPI and the private data next to stock, long CUDA kernels. In the end everything passes. |
| 2746 | later commits | later commits | A reset of each card in the middle of the work, twice. |
| 2747 | later commits | later commits | Clocks, power and fans can be set as with stock. After this round Windows started with our driver on all three cards. |
| 2748 | `a5d348e` | `b88197c` | 149 tests, all good, then the long run. |
| 2749 | `3783852` | between the two | 146 tests. The new case "write to address 0" never ends on the RTX 4060 and the RTX 3050. |
| 2750 | `3e35020` | `11c28fc` | 148 tests, all good. The first round with one driver file for two cards. |
| 2751 | `3e35020` | `11c28fc` with the sizes of an RTX 4090 | 149 tests, all good. |
| 2752 | `db0aa0f` | `63c04f6` | 149 tests, all good. |
| 2753 | `db0aa0f` | `7016ed7` of `turing-merged` | 148 tests, all good. The Turing work of FrcJules on the other two cards. |
| 2754 | `8295a77` | `a966a56` | 149 tests, all good. |
| 2755 | not public | not public | 64 of 143 tests failed, on the RTX 4060 and the RTX 3050. The first version of the smaller part for the driver was wrong: no program got a context there. The RTX PRO 4000 Blackwell worked. |
| 2756 | `4d748a4` | `fcebbf3` | 149 tests, all good. The numbers above are from this round. |
| 2757 | `4d748a4` | `fcebbf3` | Measurements only. |
| 2758 | `705f3a9` | `dae4712` | 148 of 149 tests are good. The other one met the race in FFmpeg 9.0. |
| 2759 to 2761 | up to a test build | `dae4712` | Measurements only. |
| 2762 | `9072a1b` | `3461cae` | 149 tests, all good. |
| 2763 | `9072a1b` | a test build | Measurements only: long CUDA kernels leave the card and come back. |
| 2764 to 2767 | not public | not public | Measurements only: long CUDA programs together, sleep of the PC, games. |
| 2768 | not public | not public | Windows stopped twice (bug check 0xDEAD4E56). A sum in a new piece of code for the RTX 4060 and the RTX 3050 ran over. That build was never public. |
| 2769 | `c7029c0` | `f4a5387` | 148 of 149 tests are good. `nvidia-smi -q` took more than its 60 seconds once, and 19 seconds in the later rounds. |
| 2770 to 2772 | up to `f7db79e` | up to `87d0b24` | Measurements only: Quake II RTX. |
| 2773 | `f7db79e` | `87d0b24` | 149 tests, all good, with the code for sleep. |
| 2774 | `f7db79e` | `87d0b24` | 149 tests, all good. The first round without any code that is not public. |
| 2775 | `f7db79e` | `87d0b24` | Resets on purpose, and a real hang of each card. |
| 2776 | `f7db79e` | `87d0b24` | Measurements only. |
| 2777 | `1a373b7` | `a1f272b` | No tests: a setting from the round before was still on. |
| 2778 | `1a373b7` | `01b2fda` of `turing-merged` | 149 tests, all good. Both bits of a page of a memory pool change in one step, and FrcJules' golden context with its instance block in video memory. |

## What was wrong

| Seen | Cause | Commits |
|---|---|---|
| On an RTX 4090 a CUDA kernel of 30 s never came back when another program used the card. Olifff found it (pull request #87) | With 128 shader processors the buffer for stopped shaders takes 32 MiB. The window for such buffers was too small, so the kernel could not be stopped, and Windows reset the engine | `059cdda` |
| CUDA waited for ever after the reset of an engine, and after a kernel had written to address 0 | For an error number that it does not know, `nvcuda64.dll` asks the shader units, and it waits for ever when they know nothing | `441f991`, `2e82d3e`, `36c8204`, `73820a3` |
| On an RTX 4090 a CUDA kernel of 30 s ended with an error after 7 s. Olifff found it | CUDA has a node of its own, but `nvcuda64.dll` uses it only when a word of the private data is 1. The driver wrote that word only for boards that it had a table for | `f911283` |
| CUDA kernels of more than a minute were ended | The driver gave a channel up when it stood still for 60 s. That was for a PC whose watchdog is off | `451417c`, `7664d58` |
| From the 42nd or 43rd CUDA program on, a new one got an error | Tables that were too small: 64 address spaces for the whole card, and a CUDA program needs more of everything than others | `d39fa40`, `2158b30`, `d840454`, `3e35020` |
| A second card did not start with the same driver file | Its state was kept once per file | `d4a189e`, `caac2d7` |
| `cuvidGetDecoderCaps` said that the RTX PRO 4000 Blackwell cannot decode VP9 and VP8, and only one of its two decoders was used | The private data did not name the decoders and what they can do | `27a9405`, `7a39e48` |
| UPLOAD heaps of Direct3D 12 were in video memory on the RTX PRO 4000 Blackwell, where the processor writes only half as fast | `nvwgf2umx.dll` decides that by the chipset of the PC, and the driver did not tell it which one it is | `78f95ed`, `32bc1c0` |
| `nvidia-smi` always showed 420 MiB of reserved memory | A fixed number | `6c65a6f`, `cd1057b`, `11c28fc` |
| After a reset with more than 64 busy channels the others would have kept their stuck work | A list with 64 places. Found by reading | `63c04f6`, `db0aa0f` |
| Games and videos ran 3 to 5 % slower after a CUDA program had been killed, until the driver started again | CUDA asks for a lower memory clock while it works. GSP-RM counts these wishes for each device object, and all programs share the one of the driver. So the wish of a killed program stayed | `705f3a9`, `dae4712` |
| On a Turing card no channel of a program worked. FrcJules found and fixed it on his emulated card | Since several cards can share a driver file, a card says at its start of which kind it is. Turing was not in that list, so it got page tables of Blackwell | `4a62858` in `turing-merged` |
| Quake II RTX stopped while it was loading, on the RTX 4060 and the RTX 3050 | The library sends more than 2000 pieces in one job when nobody tells it how long a job may be | `bd71af9` |
| Clearing an image took up to ten times as long | The images of Vulkan never got a compressed page kind | `c7029c0`, `f4a5387` |
| The indirect lighting of Quake II RTX took 3.4 ms on the RTX PRO 4000 Blackwell (stock 0.9) | The card never kept anything from the memory of the PC in its cache. The library says for each allocation whether it may | `f7db79e`, `87d0b24` |
