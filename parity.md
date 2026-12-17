# RTX 5090 driver parity plan

## 1. The 403 measured ranges

**4,673 of 52,728 reply bytes differed in 403 disjoint runs.** This is one fixed private adapter query on one GB202. The plan starts with every changed range, then follows the producing code. A difference can be a missing operation, a legitimate local identity, a volatile sample or a different policy. Closing a range means explaining and testing the behavior. Copying the observed values would invalidate the comparison.

Baseline on 2026-12-16, x64 Windows guest, MTT 1920×1080. NVIDIA 32.0.16.2101 (621.01) and [nvdriver-windows 20.0.16.2467](https://github.com/nvdriver/nvdriver-windows/tree/87b0d5c2f1aa2bb060c30740a173f93bfe40c58d) ran on the same physical RTX 5090 on separate boots. The [paired probe](tools/observe_private.md#compare-the-same-full-nvdx-query-across-boots) sent each driver an independently built KMT type 0 NVDX request of size `0xcdf8` with input flag `+0x14` clear. Both calls succeeded. The reference stayed in a pipe and host RAM across the change of driver. The ledger retains differences and aggregate coverage. It contains no complete replies, personal identifiers or vendor payloads.

[Writer map](#writer-map-and-decisions) · [Scheduler](#2-scheduler-architecture) · [Submission](#3-command-submission) · [Synchronization](#4-synchronization-and-recovery) · [Power](#5-power-management) · [Whole-driver sweep](#6-whole-driver-sweep) · [Second pass](#second-pass-through-shared-callbacks) · [Coverage and open RVAs](#second-image-coverage-pass) · [Third pass](#third-pass-through-the-83-residual-routines) · [Verification order](#verification-order) · [Evidence and maintenance](#7-evidence-and-maintenance) · [Implementation log](#8-implementation-and-validation-log)

### How to read the ledger

- **B001–B403** follow the installed-driver comparison in response order. Start is inclusive and end is exclusive, both hexadecimal from the first reply byte. A single changed byte still has an explicit end. The byte count is decimal. A range can span multiple fields.
- **T** and **Q** count bytes in that exact run also flagged in the first real Togges D3D12 query and the direct/copy workload respectively, each on NVIDIA against the Rust serializer with independently supplied Windows context. Overlap tells us about offsets only. The workload comparison uses the CPU-only Rust model.
- **N** and **R** count bytes also changing in two separate processes using NVIDIA alone and 2467 alone. Zero means no overlap in that pair of observations. It cannot establish stability under other conditions. A repeat difference remains in the ledger.
- **Group** links the offsets to a writer or investigation below. The 403 IDs are permanent for this baseline. Later runs need a distinct sample ID and explicit transitions, even when only a low byte changes.

[VM] The direct test compared PID and LUID against the local process and adapter in each environment. Both relationships held. Both workloads agreed with the corrected caller record. In this sample 4,665 byte positions were flagged by the direct comparison and both stock workload comparisons. Of those, 4,660 did not change in either same-driver repeat. This is a prioritization aid. None of these counts is a defect count.


**Where to start** — A28–A29 account for 84.57% of changed bytes. The first behavioral checks are the reversed [interrupt-state conversion](#interrupt-and-completion-path), monitored-fence packet selection, [submission without confirmed work](#entry-points-and-dispatch) and [reset accounting](#preemption-timeout-and-restart). The [image inventory](#image-coverage) explains which paths remain unclassified. This is an open plan. No finding here establishes the cause of the FPS gap.

| ID | Start | End | Bytes | T | Q | N | R | Group |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| B001 | `0x00a8` | `0x00ab` | 3 | 3 | 2 | 3 | 0 | [A01](#a01) |
| B002 | `0x00ac` | `0x00af` | 3 | 3 | 0 | 3 | 0 | [A01](#a01) |
| B003 | `0x00b0` | `0x00b3` | 3 | 3 | 3 | 3 | 0 | [A01](#a01) |
| B004 | `0x00b4` | `0x00b7` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B005 | `0x00b8` | `0x00bb` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B006 | `0x00bc` | `0x00bf` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B007 | `0x00c0` | `0x00c3` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B008 | `0x00c4` | `0x00c7` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B009 | `0x00c8` | `0x00cb` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B010 | `0x00cc` | `0x00cf` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B011 | `0x00d0` | `0x00d3` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B012 | `0x00d4` | `0x00d7` | 3 | 3 | 3 | 0 | 0 | [A02](#a02) |
| B013 | `0x00e4` | `0x00e9` | 5 | 5 | 5 | 0 | 0 | [A03](#a03) |
| B014 | `0x0107` | `0x0109` | 2 | 2 | 2 | 0 | 0 | [A03](#a03) |
| B015 | `0x010c` | `0x010d` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B016 | `0x0120` | `0x0121` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B017 | `0x0143` | `0x0145` | 2 | 2 | 2 | 0 | 0 | [A03](#a03) |
| B018 | `0x0148` | `0x0149` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B019 | `0x015c` | `0x015d` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B020 | `0x0160` | `0x0161` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B021 | `0x01a5` | `0x01a6` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B022 | `0x01ad` | `0x01ae` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B023 | `0x01d2` | `0x01d3` | 1 | 1 | 1 | 0 | 0 | [A03](#a03) |
| B024 | `0x1573` | `0x1574` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B025 | `0x1577` | `0x157a` | 3 | 3 | 3 | 0 | 0 | [A04](#a04) |
| B026 | `0x157b` | `0x157d` | 2 | 2 | 2 | 0 | 0 | [A04](#a04) |
| B027 | `0x157f` | `0x1580` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B028 | `0x1584` | `0x1585` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B029 | `0x1587` | `0x1588` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B030 | `0x158b` | `0x158c` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B031 | `0x158f` | `0x1590` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B032 | `0x1593` | `0x15c2` | 47 | 47 | 47 | 0 | 0 | [A04](#a04) |
| B033 | `0x15c7` | `0x15c8` | 1 | 1 | 1 | 0 | 0 | [A04](#a04) |
| B034 | `0x1767` | `0x1769` | 2 | 2 | 2 | 0 | 0 | [A05](#a05) |
| B035 | `0x176b` | `0x176c` | 1 | 1 | 1 | 0 | 0 | [A05](#a05) |
| B036 | `0x1773` | `0x1775` | 2 | 2 | 2 | 0 | 0 | [A05](#a05) |
| B037 | `0x1777` | `0x1778` | 1 | 1 | 1 | 0 | 0 | [A05](#a05) |
| B038 | `0x187f` | `0x1882` | 3 | 3 | 3 | 0 | 0 | [A06](#a06) |
| B039 | `0x1883` | `0x1884` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B040 | `0x1887` | `0x1888` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B041 | `0x188b` | `0x188c` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B042 | `0x188f` | `0x1890` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B043 | `0x189d` | `0x189e` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B044 | `0x18a7` | `0x18a8` | 1 | 1 | 1 | 0 | 0 | [A06](#a06) |
| B045 | `0x18b7` | `0x18b9` | 2 | 2 | 2 | 0 | 0 | [A07](#a07) |
| B046 | `0x18bb` | `0x18bd` | 2 | 2 | 2 | 0 | 0 | [A07](#a07) |
| B047 | `0x18db` | `0x18dc` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B048 | `0x18e3` | `0x18e4` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B049 | `0x18e7` | `0x18e8` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B050 | `0x18eb` | `0x18ec` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B051 | `0x18ef` | `0x18f0` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B052 | `0x18f3` | `0x18f4` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B053 | `0x18f7` | `0x18f8` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B054 | `0x18fb` | `0x18fc` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B055 | `0x18ff` | `0x1900` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B056 | `0x1903` | `0x1904` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B057 | `0x1907` | `0x1908` | 1 | 1 | 1 | 0 | 0 | [A08](#a08) |
| B058 | `0x1adb` | `0x1adc` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B059 | `0x1adf` | `0x1ae0` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B060 | `0x1ae3` | `0x1ae4` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B061 | `0x1aeb` | `0x1aec` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B062 | `0x1aef` | `0x1af0` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B063 | `0x1af3` | `0x1af4` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B064 | `0x1af7` | `0x1af8` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B065 | `0x1afb` | `0x1afc` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B066 | `0x1aff` | `0x1b00` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B067 | `0x1b03` | `0x1b04` | 1 | 1 | 1 | 0 | 0 | [A09](#a09) |
| B068 | `0x1cdb` | `0x1cdd` | 2 | 2 | 2 | 0 | 0 | [A10](#a10) |
| B069 | `0x1cef` | `0x1cf3` | 4 | 4 | 4 | 0 | 0 | [A10](#a10) |
| B070 | `0x1e12` | `0x1e14` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B071 | `0x1e1a` | `0x1e1b` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B072 | `0x1e1e` | `0x1e1f` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B073 | `0x1f22` | `0x1f24` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B074 | `0x1f2a` | `0x1f2b` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B075 | `0x1f2e` | `0x1f2f` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B076 | `0x2032` | `0x2033` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B077 | `0x203e` | `0x203f` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B078 | `0x2142` | `0x2143` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B079 | `0x214e` | `0x214f` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B080 | `0x29c2` | `0x29c4` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B081 | `0x29ca` | `0x29cb` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B082 | `0x29ce` | `0x29cf` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B083 | `0x2ad2` | `0x2ad4` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B084 | `0x2ada` | `0x2adb` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B085 | `0x2ade` | `0x2adf` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B086 | `0x2be2` | `0x2be4` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B087 | `0x2bea` | `0x2beb` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B088 | `0x2bee` | `0x2bef` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B089 | `0x2cf2` | `0x2cf4` | 2 | 2 | 2 | 0 | 0 | [A11](#a11) |
| B090 | `0x2cfa` | `0x2cfb` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B091 | `0x2cfe` | `0x2cff` | 1 | 1 | 1 | 0 | 0 | [A11](#a11) |
| B092 | `0x6fc4` | `0x6fc6` | 2 | 2 | 2 | 0 | 0 | [A12](#a12) |
| B093 | `0x6fc8` | `0x6fc9` | 1 | 1 | 1 | 0 | 0 | [A12](#a12) |
| B094 | `0x710b` | `0x710c` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B095 | `0x710f` | `0x7110` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B096 | `0x7113` | `0x7114` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B097 | `0x7117` | `0x7119` | 2 | 2 | 2 | 0 | 0 | [A13](#a13) |
| B098 | `0x711b` | `0x711c` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B099 | `0x711f` | `0x7121` | 2 | 2 | 2 | 0 | 0 | [A13](#a13) |
| B100 | `0x721b` | `0x721c` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B101 | `0x721f` | `0x7220` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B102 | `0x7223` | `0x7224` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B103 | `0x7227` | `0x7228` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B104 | `0x722b` | `0x722c` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B105 | `0x722f` | `0x7230` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B106 | `0x7233` | `0x7234` | 1 | 1 | 1 | 0 | 0 | [A13](#a13) |
| B107 | `0x7237` | `0x7247` | 16 | 16 | 16 | 0 | 0 | [A13](#a13) |
| B108 | `0x731f` | `0x7324` | 5 | 5 | 5 | 0 | 0 | [A14](#a14) |
| B109 | `0x732f` | `0x7330` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B110 | `0x733b` | `0x733c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B111 | `0x7343` | `0x7344` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B112 | `0x734f` | `0x7350` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B113 | `0x7367` | `0x7368` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B114 | `0x7377` | `0x7378` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B115 | `0x738f` | `0x7390` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B116 | `0x739f` | `0x73a0` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B117 | `0x73ab` | `0x73ac` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B118 | `0x73b7` | `0x73b8` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B119 | `0x73c7` | `0x73c8` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B120 | `0x73cf` | `0x73d0` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B121 | `0x73d3` | `0x73d4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B122 | `0x73db` | `0x73dc` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B123 | `0x73df` | `0x73e0` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B124 | `0x73e3` | `0x73e4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B125 | `0x73ef` | `0x73f0` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B126 | `0x73f3` | `0x73f4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B127 | `0x7403` | `0x7404` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B128 | `0x7417` | `0x7418` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B129 | `0x741b` | `0x741c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B130 | `0x742b` | `0x742c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B131 | `0x743f` | `0x7440` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B132 | `0x7443` | `0x7444` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B133 | `0x7453` | `0x7454` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B134 | `0x7467` | `0x7468` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B135 | `0x746b` | `0x746c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B136 | `0x747b` | `0x747c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B137 | `0x748f` | `0x7490` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B138 | `0x7493` | `0x7494` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B139 | `0x74a3` | `0x74a4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B140 | `0x74b7` | `0x74b8` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B141 | `0x74bb` | `0x74bc` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B142 | `0x74cb` | `0x74cc` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B143 | `0x74df` | `0x74e0` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B144 | `0x74e3` | `0x74e4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B145 | `0x74eb` | `0x74ec` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B146 | `0x74f3` | `0x74f4` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B147 | `0x7507` | `0x7508` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B148 | `0x750b` | `0x750c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B149 | `0x751b` | `0x751c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B150 | `0x752f` | `0x7530` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B151 | `0x7533` | `0x7534` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B152 | `0x7543` | `0x7544` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B153 | `0x7547` | `0x7548` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B154 | `0x7557` | `0x7558` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B155 | `0x755b` | `0x755c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B156 | `0x756b` | `0x756c` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B157 | `0x756f` | `0x7570` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B158 | `0x757f` | `0x7580` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B159 | `0x7583` | `0x7584` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B160 | `0x7593` | `0x7594` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B161 | `0x7597` | `0x7598` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B162 | `0x75a7` | `0x75a8` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B163 | `0x75ab` | `0x75ac` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B164 | `0x75bb` | `0x75bc` | 1 | 1 | 1 | 0 | 0 | [A15](#a15) |
| B165 | `0x77ff` | `0x7800` | 1 | 1 | 1 | 0 | 0 | [A16](#a16) |
| B166 | `0x7803` | `0x7804` | 1 | 1 | 1 | 0 | 0 | [A17](#a17) |
| B167 | `0x786c` | `0x7870` | 4 | 4 | 4 | 0 | 0 | [A17](#a17) |
| B168 | `0x787f` | `0x7880` | 1 | 1 | 1 | 0 | 0 | [A17](#a17) |
| B169 | `0x7881` | `0x7882` | 1 | 1 | 1 | 0 | 0 | [A17](#a17) |
| B170 | `0x78d1` | `0x78d4` | 3 | 3 | 3 | 0 | 0 | [A17](#a17) |
| B171 | `0x78e4` | `0x78e6` | 2 | 2 | 2 | 0 | 0 | [A17](#a17) |
| B172 | `0x792d` | `0x7930` | 3 | 3 | 3 | 0 | 0 | [A17](#a17) |
| B173 | `0x7c53` | `0x7c54` | 1 | 1 | 1 | 0 | 0 | [A18](#a18) |
| B174 | `0x7c57` | `0x7c58` | 1 | 1 | 1 | 0 | 0 | [A18](#a18) |
| B175 | `0x7c6f` | `0x7c71` | 2 | 0 | 0 | 2 | 2 | [A19](#a19) |
| B176 | `0x7d47` | `0x7d48` | 1 | 1 | 1 | 0 | 0 | [A20](#a20) |
| B177 | `0x7d4c` | `0x7d4d` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B178 | `0x7d54` | `0x7d5a` | 6 | 6 | 6 | 0 | 0 | [A21](#a21) |
| B179 | `0x7d5b` | `0x7d5d` | 2 | 2 | 2 | 0 | 0 | [A21](#a21) |
| B180 | `0x7d63` | `0x7d68` | 5 | 5 | 5 | 0 | 0 | [A21](#a21) |
| B181 | `0x7d6a` | `0x7d78` | 14 | 14 | 14 | 0 | 0 | [A21](#a21) |
| B182 | `0x7d79` | `0x7d7c` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B183 | `0x7d7d` | `0x7d7e` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B184 | `0x7d7f` | `0x7d94` | 21 | 21 | 21 | 0 | 0 | [A21](#a21) |
| B185 | `0x7d95` | `0x7d98` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B186 | `0x7d9a` | `0x7da6` | 12 | 12 | 12 | 0 | 0 | [A21](#a21) |
| B187 | `0x7da7` | `0x7daa` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B188 | `0x7dac` | `0x7dad` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B189 | `0x7db0` | `0x7db1` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B190 | `0x7db2` | `0x7db7` | 5 | 5 | 5 | 0 | 0 | [A21](#a21) |
| B191 | `0x7db8` | `0x7dbf` | 7 | 7 | 7 | 0 | 0 | [A21](#a21) |
| B192 | `0x7dc2` | `0x7dc3` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B193 | `0x7dc4` | `0x7df6` | 50 | 50 | 50 | 0 | 0 | [A21](#a21) |
| B194 | `0x7df7` | `0x7df9` | 2 | 2 | 2 | 0 | 0 | [A21](#a21) |
| B195 | `0x7dfa` | `0x7dfc` | 2 | 2 | 2 | 0 | 0 | [A21](#a21) |
| B196 | `0x7dfe` | `0x7dff` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B197 | `0x7e00` | `0x7e04` | 4 | 4 | 4 | 0 | 0 | [A21](#a21) |
| B198 | `0x7e05` | `0x7e06` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B199 | `0x7e07` | `0x7e0b` | 4 | 4 | 4 | 0 | 0 | [A21](#a21) |
| B200 | `0x7e0c` | `0x7e14` | 8 | 8 | 8 | 0 | 0 | [A21](#a21) |
| B201 | `0x7e15` | `0x7e18` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B202 | `0x7e1a` | `0x7e26` | 12 | 12 | 12 | 0 | 0 | [A21](#a21) |
| B203 | `0x7e27` | `0x7e2a` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B204 | `0x7e2c` | `0x7e38` | 12 | 12 | 12 | 0 | 0 | [A21](#a21) |
| B205 | `0x7e39` | `0x7e3c` | 3 | 3 | 3 | 0 | 0 | [A21](#a21) |
| B206 | `0x7e3e` | `0x7e3f` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B207 | `0x7e52` | `0x7e53` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B208 | `0x7f54` | `0x7f55` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B209 | `0x7f57` | `0x7f58` | 1 | 1 | 1 | 0 | 0 | [A21](#a21) |
| B210 | `0x9e5c` | `0x9e5d` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B211 | `0x9e60` | `0x9e61` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B212 | `0x9e63` | `0x9e64` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B213 | `0x9e6b` | `0x9e6c` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B214 | `0x9e6f` | `0x9e71` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B215 | `0x9e73` | `0x9e75` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B216 | `0x9e77` | `0x9e78` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B217 | `0x9e7b` | `0x9e7c` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B218 | `0x9e7f` | `0x9e81` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B219 | `0x9e83` | `0x9e84` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B220 | `0x9e9b` | `0x9e9e` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B221 | `0x9e9f` | `0x9ea2` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B222 | `0x9eab` | `0x9eae` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B223 | `0x9eaf` | `0x9eb2` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B224 | `0x9eb3` | `0x9eb4` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B225 | `0x9ecb` | `0x9ecd` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B226 | `0x9ecf` | `0x9ed0` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B227 | `0x9ed1` | `0x9ed2` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B228 | `0x9ed3` | `0x9ed5` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B229 | `0x9ed7` | `0x9ed9` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B230 | `0x9edb` | `0x9edc` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B231 | `0x9edd` | `0x9ede` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B232 | `0x9edf` | `0x9ee1` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B233 | `0x9ee7` | `0x9ee9` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B234 | `0x9eeb` | `0x9eee` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B235 | `0x9ef7` | `0x9ef8` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B236 | `0x9efb` | `0x9efd` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B237 | `0x9eff` | `0x9f00` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B238 | `0x9f01` | `0x9f02` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B239 | `0x9f03` | `0x9f04` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B240 | `0x9f05` | `0x9f08` | 3 | 3 | 3 | 0 | 0 | [A22](#a22) |
| B241 | `0x9f0b` | `0x9f0d` | 2 | 2 | 2 | 0 | 0 | [A22](#a22) |
| B242 | `0x9f0e` | `0x9f33` | 37 | 37 | 37 | 0 | 0 | [A22](#a22) |
| B243 | `0xadcb` | `0xadcc` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B244 | `0xadcf` | `0xadd0` | 1 | 1 | 1 | 0 | 0 | [A22](#a22) |
| B245 | `0xb760` | `0xb761` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B246 | `0xb762` | `0xb763` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B247 | `0xb764` | `0xb765` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B248 | `0xb766` | `0xb767` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B249 | `0xb768` | `0xb769` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B250 | `0xb76a` | `0xb76b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B251 | `0xb76c` | `0xb76d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B252 | `0xb76e` | `0xb76f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B253 | `0xb770` | `0xb771` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B254 | `0xb772` | `0xb773` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B255 | `0xb774` | `0xb775` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B256 | `0xb776` | `0xb777` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B257 | `0xb778` | `0xb779` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B258 | `0xb77a` | `0xb77b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B259 | `0xb77c` | `0xb77d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B260 | `0xb77e` | `0xb77f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B261 | `0xb780` | `0xb781` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B262 | `0xb782` | `0xb783` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B263 | `0xb784` | `0xb785` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B264 | `0xb786` | `0xb787` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B265 | `0xb788` | `0xb789` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B266 | `0xb78a` | `0xb78b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B267 | `0xb78c` | `0xb78d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B268 | `0xb78e` | `0xb78f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B269 | `0xb790` | `0xb791` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B270 | `0xb792` | `0xb793` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B271 | `0xb794` | `0xb795` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B272 | `0xb796` | `0xb797` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B273 | `0xb798` | `0xb799` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B274 | `0xb79a` | `0xb79b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B275 | `0xb79c` | `0xb79d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B276 | `0xb79e` | `0xb79f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B277 | `0xb7a0` | `0xb7a1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B278 | `0xb7a2` | `0xb7a3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B279 | `0xb7a4` | `0xb7a5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B280 | `0xb7a6` | `0xb7a7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B281 | `0xb7a8` | `0xb7a9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B282 | `0xb7aa` | `0xb7ab` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B283 | `0xb7ac` | `0xb7ad` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B284 | `0xb7ae` | `0xb7af` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B285 | `0xb7b0` | `0xb7b1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B286 | `0xb7b2` | `0xb7b3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B287 | `0xb7b4` | `0xb7b5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B288 | `0xb7b6` | `0xb7b7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B289 | `0xb7b8` | `0xb7b9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B290 | `0xb7ba` | `0xb7bb` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B291 | `0xb7bc` | `0xb7bd` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B292 | `0xb7be` | `0xb7bf` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B293 | `0xb7c0` | `0xb7c1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B294 | `0xb7c2` | `0xb7c3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B295 | `0xb7c4` | `0xb7c5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B296 | `0xb7c6` | `0xb7c7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B297 | `0xb7c8` | `0xb7c9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B298 | `0xb7ca` | `0xb7cb` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B299 | `0xb7cc` | `0xb7cd` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B300 | `0xb7ce` | `0xb7cf` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B301 | `0xb7d0` | `0xb7d1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B302 | `0xb7d2` | `0xb7d3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B303 | `0xb7d4` | `0xb7d5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B304 | `0xb7d6` | `0xb7d7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B305 | `0xb7d8` | `0xb7d9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B306 | `0xb7da` | `0xb7db` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B307 | `0xb7dc` | `0xb7dd` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B308 | `0xb7de` | `0xb7df` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B309 | `0xb7e0` | `0xb7e1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B310 | `0xb7e2` | `0xb7e3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B311 | `0xb7e4` | `0xb7e5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B312 | `0xb7e6` | `0xb7e7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B313 | `0xb7e8` | `0xb7e9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B314 | `0xb7ea` | `0xb7eb` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B315 | `0xb7ec` | `0xb7ed` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B316 | `0xb7ee` | `0xb7ef` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B317 | `0xb7f0` | `0xb7f1` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B318 | `0xb7f2` | `0xb7f3` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B319 | `0xb7f4` | `0xb7f5` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B320 | `0xb7f6` | `0xb7f7` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B321 | `0xb7f8` | `0xb7f9` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B322 | `0xb7fa` | `0xb7fb` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B323 | `0xb7fc` | `0xb7fd` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B324 | `0xb7fe` | `0xb7ff` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B325 | `0xb800` | `0xb801` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B326 | `0xb802` | `0xb803` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B327 | `0xb804` | `0xb805` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B328 | `0xb806` | `0xb807` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B329 | `0xb808` | `0xb809` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B330 | `0xb80a` | `0xb80b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B331 | `0xb80c` | `0xb80d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B332 | `0xb80e` | `0xb80f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B333 | `0xb810` | `0xb811` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B334 | `0xb812` | `0xb813` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B335 | `0xb814` | `0xb815` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B336 | `0xb816` | `0xb817` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B337 | `0xb818` | `0xb819` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B338 | `0xb81a` | `0xb81b` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B339 | `0xb81c` | `0xb81d` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B340 | `0xb81e` | `0xb81f` | 1 | 1 | 1 | 0 | 0 | [A23](#a23) |
| B341 | `0xb96a` | `0xb96c` | 2 | 2 | 2 | 0 | 0 | [A24](#a24) |
| B342 | `0xb971` | `0xb974` | 3 | 3 | 3 | 0 | 0 | [A24](#a24) |
| B343 | `0xb982` | `0xb985` | 3 | 3 | 3 | 0 | 0 | [A24](#a24) |
| B344 | `0xbcc0` | `0xbcc1` | 1 | 1 | 1 | 0 | 0 | [A25](#a25) |
| B345 | `0xbcc6` | `0xbcc8` | 2 | 2 | 2 | 0 | 0 | [A26](#a26) |
| B346 | `0xbcc9` | `0xbccc` | 3 | 3 | 3 | 0 | 0 | [A26](#a26) |
| B347 | `0xbcd2` | `0xbcd4` | 2 | 2 | 2 | 0 | 0 | [A26](#a26) |
| B348 | `0xbcdd` | `0xbcde` | 1 | 1 | 1 | 0 | 0 | [A27](#a27) |
| B349 | `0xbce0` | `0xbce1` | 1 | 1 | 1 | 0 | 0 | [A27](#a27) |
| B350 | `0xbce4` | `0xbce5` | 1 | 1 | 1 | 0 | 0 | [A27](#a27) |
| B351 | `0xbce8` | `0xbcea` | 2 | 2 | 2 | 0 | 0 | [A28](#a28) |
| B352 | `0xbcec` | `0xbd07` | 27 | 27 | 27 | 0 | 0 | [A29](#a29) |
| B353 | `0xbd08` | `0xbd2c` | 36 | 36 | 36 | 0 | 0 | [A29](#a29) |
| B354 | `0xbd31` | `0xbd40` | 15 | 15 | 15 | 0 | 0 | [A29](#a29) |
| B355 | `0xbd41` | `0xbded` | 172 | 172 | 172 | 0 | 0 | [A29](#a29) |
| B356 | `0xbdee` | `0xbdf2` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B357 | `0xbdf3` | `0xbdfb` | 8 | 8 | 8 | 0 | 0 | [A29](#a29) |
| B358 | `0xbdfc` | `0xbe45` | 73 | 73 | 73 | 0 | 0 | [A29](#a29) |
| B359 | `0xbe46` | `0xbeff` | 185 | 185 | 185 | 0 | 0 | [A29](#a29) |
| B360 | `0xbf00` | `0xc03f` | 319 | 319 | 319 | 0 | 0 | [A29](#a29) |
| B361 | `0xc040` | `0xc044` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B362 | `0xc045` | `0xc172` | 301 | 301 | 301 | 0 | 0 | [A29](#a29) |
| B363 | `0xc173` | `0xc20b` | 152 | 152 | 152 | 0 | 0 | [A29](#a29) |
| B364 | `0xc20c` | `0xc210` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B365 | `0xc211` | `0xc219` | 8 | 8 | 8 | 0 | 0 | [A29](#a29) |
| B366 | `0xc21a` | `0xc231` | 23 | 23 | 23 | 0 | 0 | [A29](#a29) |
| B367 | `0xc232` | `0xc278` | 70 | 70 | 70 | 0 | 0 | [A29](#a29) |
| B368 | `0xc279` | `0xc41d` | 420 | 420 | 420 | 0 | 0 | [A29](#a29) |
| B369 | `0xc41e` | `0xc44d` | 47 | 47 | 47 | 0 | 0 | [A29](#a29) |
| B370 | `0xc44e` | `0xc4a5` | 87 | 87 | 87 | 0 | 0 | [A29](#a29) |
| B371 | `0xc4a6` | `0xc4aa` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B372 | `0xc4ab` | `0xc55f` | 180 | 180 | 180 | 0 | 0 | [A29](#a29) |
| B373 | `0xc561` | `0xc6be` | 349 | 349 | 349 | 0 | 0 | [A29](#a29) |
| B374 | `0xc6bf` | `0xc6c0` | 1 | 1 | 1 | 0 | 0 | [A29](#a29) |
| B375 | `0xc6c3` | `0xc6d2` | 15 | 15 | 15 | 0 | 0 | [A29](#a29) |
| B376 | `0xc6d3` | `0xc77c` | 169 | 169 | 169 | 0 | 0 | [A29](#a29) |
| B377 | `0xc77d` | `0xc781` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B378 | `0xc782` | `0xc78a` | 8 | 8 | 8 | 0 | 0 | [A29](#a29) |
| B379 | `0xc78b` | `0xc88e` | 259 | 259 | 259 | 0 | 0 | [A29](#a29) |
| B380 | `0xc88f` | `0xc8e6` | 87 | 87 | 87 | 0 | 0 | [A29](#a29) |
| B381 | `0xc8e7` | `0xc8f8` | 17 | 17 | 17 | 0 | 0 | [A29](#a29) |
| B382 | `0xc8f9` | `0xc8fa` | 1 | 1 | 1 | 0 | 0 | [A29](#a29) |
| B383 | `0xc8fb` | `0xc8fc` | 1 | 1 | 1 | 0 | 0 | [A29](#a29) |
| B384 | `0xc8fd` | `0xc8fe` | 1 | 1 | 1 | 0 | 0 | [A29](#a29) |
| B385 | `0xc8ff` | `0xc900` | 1 | 1 | 1 | 0 | 0 | [A29](#a29) |
| B386 | `0xc901` | `0xc910` | 15 | 15 | 15 | 0 | 0 | [A29](#a29) |
| B387 | `0xc911` | `0xca82` | 369 | 369 | 369 | 0 | 0 | [A29](#a29) |
| B388 | `0xca83` | `0xca87` | 4 | 4 | 4 | 0 | 0 | [A29](#a29) |
| B389 | `0xca88` | `0xcaa7` | 31 | 31 | 31 | 0 | 0 | [A29](#a29) |
| B390 | `0xcaa8` | `0xcbd0` | 296 | 296 | 296 | 0 | 0 | [A29](#a29) |
| B391 | `0xcbd1` | `0xcc27` | 86 | 86 | 86 | 0 | 0 | [A29](#a29) |
| B392 | `0xcc28` | `0xcc89` | 97 | 97 | 97 | 0 | 0 | [A29](#a29) |
| B393 | `0xcc8c` | `0xcc8d` | 1 | 1 | 1 | 0 | 0 | [A30](#a30) |
| B394 | `0xcc90` | `0xcc91` | 1 | 1 | 1 | 0 | 0 | [A30](#a30) |
| B395 | `0xccac` | `0xccae` | 2 | 0 | 0 | 0 | 0 | [A31](#a31) |
| B396 | `0xccd4` | `0xccd5` | 1 | 1 | 1 | 0 | 0 | [A32](#a32) |
| B397 | `0xccd8` | `0xccd9` | 1 | 1 | 1 | 0 | 0 | [A32](#a32) |
| B398 | `0xcdb8` | `0xcdba` | 2 | 2 | 2 | 0 | 0 | [A33](#a33) |
| B399 | `0xcdbc` | `0xcdbe` | 2 | 2 | 2 | 0 | 0 | [A33](#a33) |
| B400 | `0xcdd3` | `0xcdd5` | 2 | 2 | 2 | 0 | 0 | [A34](#a34) |
| B401 | `0xcdda` | `0xcddb` | 1 | 1 | 1 | 0 | 0 | [A34](#a34) |
| B402 | `0xcde1` | `0xcde3` | 2 | 2 | 2 | 0 | 0 | [A34](#a34) |
| B403 | `0xcde8` | `0xcde9` | 1 | 1 | 1 | 0 | 0 | [A35](#a35) |
| **403** | | | **4,673** | **4,669** | **4,665** | **11** | **2** | |

Outside these ranges T also flagged CPU speed at `+0x44`. Q added nothing outside them. NVIDIA repeats changed 11 bytes, nine in the current clocks and two in the PID. The port repeats changed two PID bytes. Against installed 2467 the same model had zero differing bytes on Togges and one at `+0x44` on direct/copy. See the [published test record](analysis/closed-driver-621/wddm-submission-audit.md#installed-build-2467).

### Writer map and decisions

Each group has one bounded verification task. **Observed** denotes a paired measurement, **derived** a code path, **open** a missing causal assignment and **explained** an expected local difference. Addresses refer to 621.01 unless otherwise stated. A confirmed writer can still have an unknown purpose.

| Group | B IDs | Bytes | Producer or field | Evidence and next check |
|---|---|---:|---|---|
| <a id="a01"></a>A01 | 001–003 | 9 | Current clocks | **Observed, variable.** Current graphics, memory and domain 8 in kHz. Stock 195000 / 405000 / 600000 here. Port 2407000 / 14001000 / 1950000 fixed. Follow selector 2 at `14194e550` and the override at `141956654`. Compare by sample time and validity (P01). |
| <a id="a02"></a>A02 | 004–012 | 27 | Performance rows | **Observed, missing.** Three stock triples starting at +b4, +c0, +cc versus zeros. Follow the later writers through `1419566c5`, including fallback when the third source fails. Test independently of idle clocks (P02). |
| <a id="a03"></a>A03 | 013–023 | 17 | Adapter capabilities | **Derived, partial.** Base serializer `141950510` takes adapter+19e8, destination +20. E.g. cache+181c becomes reply+e4. Port reconstructs selected BUS/FB and class entries. Trace each remaining index at adapter initialization, including the split at cache+1824. Test unsupported indices and preservation of neighbors. |
| <a id="a04"></a>A04 | 024–033 | 59 | Cached table | **Derived.** `141950a50` addresses base+1553. Port leaves holes before its +15cb UUID. Trace the cached descriptor source and terminator including the 47-byte interior run. Verify evidence of identity separately from feature bits. |
| <a id="a05"></a>A05 | 034–037 | 6 | Secondary descriptor | **Derived.** `1419562be` starts a different copy at +1767 after base serialization. Port sets +1763. Identify static table version and prove bounds and which consumers inspect the four runs. |
| <a id="a06"></a>A06 | 038–044 | 9 | Identity and policy | **Open semantics.** `141950cbd/d05` and `141956276–2be` include a late clear and conditional replacement at +18a7. Port supplies PCI fields directly. Check the +189f bit 27 gate and trace +187f through +189d independently. |
| <a id="a07"></a>A07 | 045–046 | 4 | Flag accumulation | **Derived, two owners.** Base+1897 accumulates flags and base+189b begins a 32-byte copy. +18b7 changes again at `1419565c2`, `141957245`, `141957592–6ff` and `141957b00`. Reconstruct each predicate before interpreting the bits. +18bb belongs to the adjacent copy. |
| <a id="a08"></a>A08 | 047–057 | 11 | First vector | **Derived.** `141950f12` copies 0x200 bytes from cache+18b8 to reply+18db. Trace initialization of each nonmatching DWORD, sparse indices and the null path. Compare values by index. |
| <a id="a09"></a>A09 | 058–067 | 10 | Second vector | **Derived.** `141950fa2` uses cache+1ab8 for reply+1adb. A separate 0x200-byte region has a different mismatch pattern. Find the producer and verify it independently. |
| <a id="a10"></a>A10 | 068–069 | 6 | Node masks and attributes | **Derived.** `141956a38–c87` emits two bitmaps then ordinal bytes at +1ce3. The runs hit +1cdb and four ordinal bytes. Rebuild from selected nodes and mode, compare by ID and verify the second bitmap too (S02). |
| <a id="a11"></a>A11 | 070–091 | 28 | Node attachments | **Derived.** +1d02 has 31 slots of stride 0x110. Port populates a five-node subset. Translate the differing slots through A15, compare flag/engine fields for shared IDs before counting missing attachments. Test padding and unused slots. |
| <a id="a12"></a>A12 | 092–093 | 3 | GR context header | **Derived, omitted header.** `141955c60` under the graphics gate uses RM 00801707 selector 8. Response +8 and +4 feed +6fc3 and +6fc7 respectively. Port begins its ZCULL values at +6fcb. Test independent query failure and no-GR paths. |
| <a id="a13"></a>A13 | 094–107 | 31 | Provider snapshot | **Derived, display owner.** `1419573d9` uses virtual slot +2e8, temporary size 0x220. Bytes from temporary +c span 0x214 bytes at +710b. Compare success, failure and tail clearing before naming fields. [Producer](#private-reply-producers-and-vblank). |
| <a id="a14"></a>A14 | 108 | 5 | RM query before node list | **Derived.** RM 20800102, length 0x244 at `141957824`. Stores from +8/+10 at `14195786b–875` precede the node table. B108 straddles the two output words. Verify the alternate cached QWORD at adapter+21130 selected at `14195775e–79e` by global bit 2, +14 and virtual +2a8. |
| <a id="a15"></a>A15 | 109–164 | 56 | Scheduler rows | **Observed, mode dependent.** `1419442a0` and `141957885–8ab` publish 0x28-byte rows at +7327. 56 runs include ordinal shifts. Separate membership, order and per-ID data. Check all 31 slots including zeros (S01–S04). |
| <a id="a16"></a>A16 | 165 | 1 | Node count | **Observed.** Count at +77ff is 17 versus 5. An additional stock configuration exposes 21. Require consistency across public counts, ordinal mapping, attachments, engine groups and the actual queue bound to each context. |
| <a id="a17"></a>A17 | 166–172 | 15 | Post-topology records | **Open provider.** `1419578d7` sends +7803 to a virtual +288 method after the +1e8 lookup. Resolve the implementation and its valid length. Check each of the seven runs before assuming these records describe engines. |
| <a id="a18"></a>A18 | 173–174 | 2 | Conditional flags | **Derived, conditional.** `14195791d–9db` initializes +7c53/+7c57 and then changes flags using +ccc8/+cccc and the +7c5b record. Trace both branches and final bit composition. |
| <a id="a19"></a>A19 | 175 | 2 | Caller identity | **Explained for this sample.** `141975c54` stamps the caller PID. Both installed drivers returned their own. Port fills the empty-table case. Stock can choose four 0x34-byte entries from 41 candidates. Exercise exact, missing, default PID 4, nonempty and teardown cases independently. |
| <a id="a20"></a>A20 | 176 | 1 | Process policy | **Open policy.** +7d47 is outside the process slots. Trace the bit-zero condition near `141975c83` and its owner. Preserve it when rebuilding A19. Verify this byte independently of the caller PID. |
| <a id="a21"></a>A21 | 177–209 | 195 | Enumerated records | **Derived, missing expansion.** At `141957a70–a88` each of up to 16 destinations at +7d4b, stride 0x210, takes its key from +9e5b+i×0xf8 then invokes virtual +d10. Test partial failure with continued enumeration. [Producer](#private-reply-producers-and-vblank). |
| <a id="a22"></a>A22 | 210–244 | 93 | Source enumeration | **Derived, missing enumeration.** `1419579e7–ad0` selects by +add7 or virtual +1d8. Virtual +990 fills +9e4b, stride 0xf8, with count at +adcb. +adcf tests display +5344 == 1. Test null, 0/1/16/17 and final +d20 call with +addb even at zero count. [Producer](#private-reply-producers-and-vblank). |
| <a id="a23"></a>A23 | 245–340 | 96 | Text slot | **Derived, likely local text.** 96 single-byte runs at two-byte spacing. `1419566e4` uses adapter+4570 with capacity 260, limit 259. Identify whose text this is. Verify termination and truncation without recording local strings. [Producer](#private-reply-producers-and-vblank). |
| <a id="a24"></a>A24 | 341–343 | 8 | Memory sizes | **Derived, distinct sizes.** `141956cd6/d97/daf` writes +b968, +b970, +b980. The third uses adapter+d548 plus one. Port uses 32607 MiB twice and omits the third. Trace reservation and segment policies, compare in bytes and keep the matching +b978 aperture control. |
| <a id="a25"></a>A25 | 344 | 1 | Version | **Explained source, policy open.** `1419571f0` reports 62101. Port explicitly targets 62147 at +bcc0. Check consistency with its companion interface and matched-version UMD before classifying this as a defect. |
| <a id="a26"></a>A26 | 345–347 | 7 | Truncated sizes | **Derived, dependent.** `141957052–075` projects the low DWORDs of A24 into +bcc4, +bcc8 and +bcd0. Port writes nearby +bccc from the aperture budget. Test truncation across 4 GiB boundaries after A24. |
| <a id="a27"></a>A27 | 348–350 | 3 | Address and size fields | **Derived.** +bce0/+bce4 come from adapter+3b58/+3b5c at `14195757e/58b`. Capability second QWORD bit 14 gates the power of two at +bcd8 (`141957083–09e`). Verify shift input, bit width and disabled case. |
| <a id="a28"></a>A28 | 351 | 2 | Cached length | **Derived, missing length.** `14195737b` publishes the cached length. Two changed bytes agree with 0x0f9e. Test absent, allocation failure, retrieval failure and oversize paths along with A29. |
| <a id="a29"></a>A29 | 352–392 | 3,950 | Cached payload | **Derived, missing data.** B352–392 are 3,950 bytes in a single 3,998-byte capacity at +bcec. The changed positions match the nonzero mask of descriptor zero exactly. See the bounded-copy analysis below. Establish supported ownership independently. |
| <a id="a30"></a>A30 | 393–394 | 2 | Late overrides | **Derived, order sensitive.** `141957221` stores virtual +3f8 result at +cc8c. `14195713a` sets +cc90 to 1. The full path clears +cc8c for adapter types 4/5 at `141952252–28d`. Verify the observed adapter type and final value. [Producer](#private-reply-producers-and-vblank). |
| <a id="a31"></a>A31 | 395 | 2 | Adapter identity | **Explained for this sample.** `141957738` stores the adapter LUID at +ccac. Both match local enumeration. Test stable binding within a boot and remapping across adapter lifetimes. |
| <a id="a32"></a>A32 | 396–397 | 2 | Adapter flags | **Observed conflict with source comment.** `1419564e6–526` uses second capability QWORD bit 4 for +ccd4, with adapter+1224a additionally required for +ccd8. Port writes zero for single GB202 based on older observations. Recheck under both scheduler modes and trace the upstream capability. [Producer](#private-reply-producers-and-vblank). |
| <a id="a33"></a>A33 | 398–399 | 4 | Global settings | **Open semantics.** `141957b74/b81` copy globals to +cdb8/+cdbc. Locate initialization and version or policy selection, then test each word separately. |
| <a id="a34"></a>A34 | 400–402 | 5 | Wide fields | **Derived.** +cdd0 from segment manager +1e8 then +230, +cdd8/+cde0 from adapter+d010/+3c88 at `1419563c6–3e2`. B400 begins inside a QWORD. Reconcile the first value with +b988 arithmetic at `141956e41–e5b`. B401 is byte 2 of the CPU aperture counter. See [accounting and tests](#root-binding-and-cpu-aperture-accounting). |
| <a id="a35"></a>A35 | 403 | 1 | Final selector | **Derived, late overwrite.** At `141957bca–c68` the preliminary OS decision is replaced. +1224a clear yields 0, enabled yields 2 for +d564 ≥ 0x2900 or nonzero +be6e, otherwise 1. Test the whole truth table and compare with A32. [Producer](#private-reply-producers-and-vblank). |

### What the counts mean

[D] A28 and A29 explain **3,952 of 4,673 differing bytes (84.57%)** in 42 runs. The remaining **721 bytes in 361 runs** include the scheduler, sizes, clocks and local identities. The two enumeration regions alone cover another 288 bytes. Byte volume gives a poor priority order for rendering.

[A/D] The full handler `1419560a0` checks the exact length, consults input +14 before clearing, then calls the base serializer at `141956266`. Follow the nested dispatch in both directions. The base moves the destination by +20 and some later stores override it. On the port start with [private reply construction](src/nvidia/src/rmapi/mod.rs#L1312), [BUS and FB](src/nvidia/src/rmapi/capabilities.rs#L146), [process header](src/nvidia/src/rmapi/mod.rs#L1270) and [final fields](src/nvidia/src/rmapi/mod.rs#L1654). Offsets, bit masks, statuses and VAs in the following comparisons are hexadecimal unless labeled or expressed as counts. Node IDs and WDK query types use decimal. A shortened VA after a slash or dash retains the leading digits of the first VA. For each group identify the upstream constructor, current owner, last writer, status on failure and first reader in the matched UMD. Include compact and full selectors, cold and cached, absent inputs, wrong size and alternate +14 in offline fixtures. The current measurement covers one successful full reply.

[D] For the large block, `141957328–457` synchronizes access and lazily populates adapter +56d0/+56d8 via `141976050`. Size and fetch paths `1400aac70` and `1400aabd0` select descriptor zero. Compare its size and nonzero positions with B351–392. The symmetric difference is zero. The payload ends before two bytes of padding at +cc8a. A DER sequence header and the OPM-related statuses C01E051D and C01E051E support a **provisional** Output Protection Manager interpretation. The offset mask cannot prove byte equality, certificate identity or use by any game. Check the consuming interface and supported feature contract. Keep vendor data out of source and traces. Test the copy, zero, cleanup and failure paths with synthetic data.

[VM] Positive controls in the same pair include both compact engine-mask words, 13 ordered engine IDs, segment count and both aperture limits. Both drivers denied the property request, so its returned contents remain untested. Keep these controls separate from the private scheduler node table and from actual memory residency.

## 2. Scheduler architecture

**First decision** — reconstruct the topology from capabilities and scheduler mode before changing the advertised count. The current comparison mixes the stock default and the port's software subset. Run an additional pair with software scheduling on both, then test hardware scheduling as a separate contract. Record effective mode, OS build, requested and negotiated WDDM version, adapter and physical engine for every run.

### Compare by internal ID

[O/VM] The [two stock captures](analysis/closed-driver-621/wddm-submission-audit.md#physical-engines-and-scheduler-nodes) and [port list](src/nvidia/src/rmapi/mod.rs#L1770) give these orders. IDs are decimal. Ordinals are zero based.

| Configuration | Count | IDs in order |
|---|---:|---|
| Stock default, hardware scheduling | 17 | 1, 26, 34, 11, 12, 10, 20, 21, 54, 33, 39, 28, 29, 14, 15, 16, 59 |
| Stock software scheduling | 21 | 1, 22, 26, 34, 11, 12, 10, 20, 21, 54, 33, 39, 23, 36, 24, 28, 29, 14, 15, 16, 59 |
| 2467 | 5 | 1, 11, 12, 23, 24 |

- **S01 [O] Membership.** Three shared IDs in the default pair. Stock alone has 26, 34, 10, 20, 21, 54, 33, 39, 28, 29, 14, 15, 16, 59. The port additionally has 23 and 24. The software pair shares all five at stock ordinals 0/4/5/12/14. Its omitted 16 include 22 and 36 as well as those fourteen. The change from 17 to 21 adds 22, 23, 36, 24 in that order.
- **S02 [O/D] Row contents.** For ID 1, stock default has +08=1, +14=12, +1c=1 versus 0, 4, 0. ID 12 has the same three differences with +14=32. ID 11 retains +14=4. The five software rows and their attachments were previously matched by ID. Compare all ten DWORDs, both mask bits, the ordinal byte, 0x110 attachment and public metadata together. A10/A11 and A15/A16 are two views of these choices.
- **S03 [D] Discovery.** Stock `141943c30 → 141940920` builds descriptors of stride 0x170, two reverse maps and a count. It filters 149 templates at `141396610` using available engines, excluded indices, class masks, policy and a 20/31 limit. [2467](src/nvidia/src/rmapi/mod.rs#L1802) directly serializes a constant table. Trace RM 20800170/184, 20802a01/02, 0080170e and multi-adapter 127, including failed queries. Preserve the separate 13-ID discovery result as input evidence.
- **S04 [D] Policy and derivatives.** At `141943f40` capability 54 gates per-ID mode selection. Mode 1 takes precedence over mode 0, setting descriptor bit 25 versus 19. Trace secondary flags and OS policy to actual backend selection. At `141944ed0/141945100` reproduce pruning when count × physical targets exceeds 64 and subsequent mask reconciliation. Verify reverse lookups after every change.

| ID | Stock branch to verify from `141940920`, `141943d40`, `1419402a0` and `141940750` [D] | 2467 |
|---|---|---|
| 22 | Suppress if bit 3 is set in the OR of adapter +cfb0 and +cfb4 | Absent |
| 23 | ID 1 present without bits 19/25, capability 39 and capacity below 30 | Always listed |
| 36 | After 23, capacity below 30, global `1413f4390` and capability 62 or 56 | Absent |
| 24 | Builder reaches lookup and finds 22 | Listed even without 22 |
| 28/29 | 28 depends on +3b6c, capacity and 19 or newer architecture with 20. 29 tests capability 50 and first present 11–13 | Absent |
| 14–16 | Eligible copy sources, policy/helper and four free slots under the 31 limit | Absent |
| 59 | ID 10 plus failure or nonzero result from `1419af750` | Absent |
| 55–58 | Conditional on successful nonzero policy at `1419af780` and corresponding source 19/20/21/54 | Absent in both captures. Branch coverage open |

### Scheduling work behind the tables

[D] Stock VAs identify the outer entry or a specific helper. Each missing callback below is a static registration difference. Actual Windows invocation depends on the selected interface and device capabilities.

| ID | Stock | 2467 and required comparison |
|---|---|---|
| S05 | Node × 8 + physical adapter indexing at `141904514`, `140e39c4e`. Per-engine attributes and derived sources | [Selection](src/nvidia/src/wddm_state.rs#L835) only accepts engine 0. [Channel binding](kernel-wddm/src/hw_exec.rs#L1535) maps both copy ordinals to COPY0 and the rest to GR0. Trace the actual channel, runlist, class and context role of each ID, including sibling channels. Validate two simultaneous copies. |
| S06 | `14187d360` CreateContext and `14187e960` DestroyContext, with context ownership, mode, device and process transitions | [Context creation](kernel-wddm/src/dxgk.rs#L4867) uses fixed sizes, conditional private decode and a wrapper. Compare each returned size, flags, affinity, virtual addresses, priority, paging companion, failed create and drain on destroy. Full private construction remains open. |
| S07 | `14188f790 → 1418b3750` log buffer. Capability 54, descriptor bits 19/25, count/index, addresses and header, backend selected by secondary bit 28 | Missing. Test zero count, unsupported, failed lookup, install, replace and teardown for both backends. |
| S08 | `140de3bd0 → 140e18ce0` copies priority bands and conditionally dispatches to either backend. Neither mode can also succeed | Missing. Compare all three 0x20-byte blocks, trailing field and publication on a mode change. |
| S09 | `140de3430` NotifyFocusPresent checks +f0c, +476c, adapter type and both modes | Missing. Check eligible notifications and no-op success on focus gain, loss and repeated presents. |
| S10 | `14188ef00` guarded SetContextSchedulingProperties filters bits 19/25, secondary bit 28 and context +2c0 bit 6. Eligible path passes 0x30 bytes through +560 virtual +40 | Missing. Compare accepted, suppressed, null and error branches. Track later NotifyContextPriorityChange at `1418826d0` separately from initial band setup. |
| S11 | `14188fd40 → 14190bf20` suspend. Backend +38 or fallback with pending count, saved request, empty state 3, return 103h pending, rejection rollback | Missing. Check repeated suspension, empty list, delegated completion and rejection before resume. |
| S12 | `14188e750 → 14190bbd0` resume checks owner, uses backend +30 or fallback with alternate identifiers for IDs 1/22/23/24/36. Mismatch can return C0000008 | Missing. Test owner loss, conditional atomic clear, failed resumption and destruction while pending. |
| S13 | `14188ea40` ResumeHwEngine dispatches via +378 then +50. Valid dispatch succeeds regardless of delegate result | Missing. Prove per-engine stop, reset, resume and first new submission. See Y12–Y15. |
| S14 | Hardware queue lifecycle at `14188d5c0`, `14188db60`, `140de3d00`. No CreateHwContext/DestroyHwContext stores found in the audited initializer | [Hardware-context wrappers](kernel-wddm/src/dxgk.rs#L6540) and [queue wrappers](kernel-wddm/src/dxgk.rs#L4481) exist. Check who owns the actual context, queue progress fence, scheduler log and destruction on each path. See C04–C06. |
| S15 | [Capability evidence](src/nvidia/src/rmapi/mod.rs#L1870) records stock graphics/compute preemption 0x190/0xc8 | Port advertises DMA boundary 0x64/0x64 and WDDM 2.6. Recollect negotiated caps and actual granularity under the same mode. Require working interruption, continuation and ordered completion before raising any claim. |

**Exit test** — for every selected ID, demonstrate matching public type, private row, attachments, submitted work on the intended engine, progress, preemption, reset and teardown. Preserve a smaller advertised set until the corresponding behavior is demonstrated. Test unsupported IDs and shorter output buffers without partial publication.

## 3. Command submission

**Trace one submission end to end** — WDDM entry, object lookup, validation and normalization, address space, engine selection, reservation, publication, GPU progress, OS notification and cleanup. Record skipped work explicitly. Assign a request and generation ID before validation. Keep the raw return code separate from acceptance, bytes published and actual completion.

### Entry points and dispatch

| ID | 621.01 [D] | 2467 and proof needed |
|---|---|---|
| C01 | Legacy `140de23a0` gates by adapter type/subtype, +378 service and indexed suppression at `140de24fb`. Null context can reach `140e39780`. Invalid inputs and negative delegate statuses can become success | [Legacy submit](kernel-wddm/src/dxgk.rs#L5423) rejects nulls, reserves a serial, conditionally encodes one entry and flushes the TLB. Missing channel, unencoded DMA or no hardware can leave completed_now true. Check the idle notification against accepted bytes for each branch. |
| C02 | Virtual `140de27e0` resolves via `140df53d0`, returns C00000BB for missing resolution, suppresses indexed work or +f0c set with +f0d other than 4, otherwise propagates `1418a39b0` status | [Virtual submit](kernel-wddm/src/dxgk.rs#L5491) rejects bad lanes, decodes private data or falls back to raw DMA, uses a software queue, ignores final core-submit status. Test missing resources, suppressed lanes, zero work and exhausted storage. Compare status and any publication independently. |
| C03 | ValidateSubmitCommand `14188d030 → 1418a39e0 → 140e3f4a0` resolves direct or queue context, checks predicates and private header at +218, minimum 0x10, signature 4e564441, 4/1 and reserved zero. Threshold 0x4502 selects 0x590 record, counters, copyback and stamps | Missing registered DDI. Check which interface selects it. Test both routes, normal and alternate flags, invalid context, early exits, per-device counters and C000000D normalization. Decoding entries inside C02 covers only part of this contract. |
| C04 | CreateHwQueue `14188d5c0 → 1419093a0 → 141909410` constructs the object. Capability 54 absence can be diagnostic only. Null result stored on failure with C000009A | [Create](kernel-wddm/src/dxgk.rs#L4481) reserves a fixed-table entry with progress VA and a nonpaged wrapper with rollback. Trace backing, synchronization objects, returned fields, ownership and failure after each allocation. |
| C05 | SubmitCommandToHwQueue `140de3d00 → 140e3b6b0` requires queue, private data and nonzero DMA address and size. Threshold 0x427d, flags and context choose paths. Compact type must be below 6. Updates counters, calls `140e3d4a0` and conditional backends, maps negative status to C000000D | [Wrapper](kernel-wddm/src/dxgk.rs#L4540) uses node 0 and a null queue becomes handle 0. [Core](src/nvidia/src/wddm_state.rs#L1751) builds an entry or NOP. An unrecognized handle can still reach doorbell and pending-fence logic. No equivalent private path or live ring publication is evident here. Test valid, missing, retired, full and 64-bit progress values. |
| C06 | DestroyHwQueue `14188db60` requires owner at +38, guards `140e10da0`, converts negative results to success | [Destroy](kernel-wddm/src/dxgk.rs#L4525) ignores core errors and frees wrapper. Verify drain, owner loss, double release protection, late completion and reverse cleanup order. |
| C07 | Render `141886669` dispatches context +40. RenderKm `1418872c8` and RenderGdi `141886dcb` call `14193dea0` and `14193de10` | [Render](kernel-wddm/src/dxgk.rs#L3574) checks pointers and succeeds. The latter two registrations are missing. Compare actual DMA output, patch list and status for enabled and disabled paths. Patch `141883060` itself is a success-only control on this build. |
| C08 | Present `141883530` chooses context +e0 or adapter +1d8 then +98. Contextless selection checks capability +180. PresentToHwQueue `14188de30` requires owner and invokes +e8, missing owner can yield C0000008 | [Present routes](kernel-wddm/src/dxgk.rs#L3581) accept valid pointers without these dispatches. Check present progress, returned bytes, output ownership, flip completion, MTT cross-adapter copies and the separate display path. |

[D] For C07/C08 the common work gate is +f0c clear and +476c set. Test three outcomes separately — disabled success, dispatched success and dispatched failure. The negative status filters at `141886865`, `1418838ef` and `14188e011` preserve C0000008, C0000017, C000001D, C0000096, C01E0001 and C01E0200. Render also preserves C000000D, C00000E8 and C01E0009. Present also preserves C000009A and C01E0008. Other filtered failures become C000001D. Verify branch-specific early returns separately.

### Address translation, packets and queue ownership

| ID | Comparison and unresolved work | Required discriminator |
|---|---|---|
| C09 | Root size `141881300` uses +1f0 service +30, initially zero. [Port](kernel-wddm/src/dxgk.rs#L3672) computes max(4096, 8 × PTE count) and returns 4096 for missing input. SetRoot `141888f10` uses service +28, then context +98(0) and +234 bit 2 on failed dispatch. [Port](kernel-wddm/src/dxgk.rs#L4357) installs private PDEs, disables the channel and withdraws the root on failed setup | Compare requested geometry, offset, segment, process and context binding, translation, invalidate completion, failed rebind and later submission eligibility. See [C09a](#root-page-table-size-and-writeback) and [C09b](#root-binding-and-cpu-aperture-accounting) for the concrete implementations and early exits. |
| C10 | BuildPagingBuffer `14187a710` calls field extractor `140e26cd0` and separately calls `14194ac50` at `14187aa50`. It checks +128 and +1f0, suppresses many negative results, preserves C01E0001/C01E0102. [Port](kernel-wddm/src/dxgk.rs#L5162) returns mapped errors. See [operation decoder](src/nvidia/src/wddm_state.rs#L844) | Compare every selected opcode, including unchanged output, cursor, private size, multipass restart, not-supported cases, sparse mappings, transfer, fill, discard, eviction and TLB acknowledgement. |
| C11 | Stock `141994f47` continues an unaligned cursor. `140e3802b–0bf` handles absolute and offset descriptors and distinct marker types 7/8. Port tracks bounded batches by identity and submitted span | Verify appended, split, empty, interleaved, discarded and replaced buffers, zero build GPUVA, cursor deltas and exact backing data. Preserve 2457's passing zero-fill case. |
| C12 | `1419832b1`, `141923ef0` and `140e3c750` resolve device-local parent and redirect before selecting role. `14197fb80` and `141983820` distinguish primary, producer and indexed children. [Port GR setup](kernel-wddm/src/hw_exec.rs#L887) has explicit sibling roles | Compare class, RM owner, VA space, channel group, engine, copy partner, context buffers, promotion and initial methods in order. Repeat create/destroy with parent absent, reused IDs and failed child allocation. Current completeness open. |
| C13 | Indexed `140e58bd0–140e59c88` follows conditional previous and extra serials, inclusive prefix, per-index ranges, optional additional channel at `140e595ad` and producer return. [Port](kernel-wddm/src/hw_exec.rs#L2861) splits prefix and setup, tracks a producer and stages a bounded group | Match roles, addresses by allocation and offset, each GP length, flags, waiting NOP, alternate channel and empty ranges. Resolve the extra channel's identity and finalization. Include single, multi and maximum supported lists. |
| C14 | `140e30097`, `140e303bf`, `140e59525` distinguish single spare-slot and bulk exact-fit admission. [Port](src/nvidia/src/wddm_state.rs#L516) requires strictly more free slots than requested. [Readiness](kernel-wddm/src/hw_exec.rs#L321) also requires retired pushbuffer storage | Test equality, one less, wrap, initial all-ones progress, stale read and delayed retirement. Measure stalls separately from corruption. Require a lifetime proof before relaxing admission. |
| C15 | `140e30130` and `140e2fe60` split, append, order stores, publish changed PUT, conditionally read back and ring a submission token. Producer release precedes descriptor and main acquires. [Port staging](kernel-wddm/src/hw_exec.rs#L2626) and [publication](kernel-wddm/src/hw_exec.rs#L2793) separate phases | Compare payload visibility, ordering, PUT, readback condition, token source and first GPU progress per lane. Test unchanged PUT, split at 0xfffffc, concurrent queues and rollback before first publication. |
| C16 | C02 has a finite deferred queue and a [single consumer](kernel-wddm/src/dxgk.rs#L4063). Full enqueue returns C000009A. A delayed head can retain a per-node cap and block later work. See [stock admission and consumer](#submission-queue-and-preemption-ordering) and [power-dependent routing](#power-manager-queue-selection-and-components). Live workload selection remains open. | Compare enqueue, reserve, retry, release and callback times for two independent nodes and a saturated lane. Every accepted request must retire once or have an explicit cancellation/reset disposition. Include teardown while queued. |

**Prior controls** — the [submission audit](analysis/closed-driver-621/wddm-submission-audit.md) records recovery of four missing waits in 2448, process/root work in 2450, paging and partial flush fixes through 2457. Those historical failures are regression inputs. Neither matching 14 shapes nor a passing 4,096-pixel workload proves packet ordering or full-frame correctness in 2467.

## 4. Synchronization and recovery

**Check first — interrupt polarity, fence construction and false progress.** Verify in a mock that a missing submission, pending preemption, failed reset or CPU write cannot become evidence of completed GPU work. Then compare the same ordering on the stock VM. The submitted Windows fence, internal global serial, lane serial, GPU progress word, preemption ID, monitored value and last aborted fence each have a separate meaning.

### Interrupt and completion path

| ID | Stock [D] | 2467 and acceptance test |
|---|---|---|
| Y01 | ControlInterrupt `14187bffa` forwards a Boolean. V2 `14187c41f–464` and V3 `14187c8ad–92b` convert **state == 0** to enable. Guest WDK 10.0.28000.0 shared/d3dkmddi.h defines ENABLE=0 and DISABLE=1 | [V2 and V3](kernel-wddm/src/dxgk.rs#L2522) both use **state != 0**. The conversion is reversed for both defined values. [V1](kernel-wddm/src/dxgk.rs#L5950) receives a Boolean. Trace each variant independently, including actual negotiation of V3. |
| Y02 | V1/V2 use source −3. V3 checks +10c8 and permits −3. All reach +1d8 then +4a8 with an extra argument from `140e4fa80`. Negative results can become C0000002 | V2 calls display control for source 0. V3 passes through the source. Both ignore the display result and return mapped core status. The [core](src/nvidia/src/wddm_state.rs#L1560) toggles a software mask. Compare source, interrupt type, invalid adapter, enable/disable, repeated calls and actual delivery. |
| Y03 | ISR `1400bd740 → 140df5400 → 140e25e50` brackets +4988, checks +c2c bit 6 and uses the result of `1400e5cb0` to claim. Mode and +ee8 select `140df9de0` or `140e26390`. Deferred insertion requires bit 4 | [ISR](kernel-wddm/src/dxgk.rs#L6304) always returns false. Resolve source handling, ownership, acknowledgement, coalescing, deferred insertion and drain. Test unowned, spurious, simultaneous and masked events without double delivery. |
| Y04 | DPC `1400bd4a0 → 140df52c0 → 140e25280` brackets +4990, checks +ee8 and operational state, resolves a +18 callback, conditionally calls `140e25ed0` | [DPC](kernel-wddm/src/dxgk.rs#L6317) checks GSP queue use, records completion under a lock then calls NotifyDpc. [Poller](kernel-wddm/src/dxgk.rs#L3865) scans semaphores and also consumes queued submissions. Compare actual callback order, IRQL, lock ownership, wake latency and number of notifications. |
| Y05 | QueryCurrentFence `141884680 → 140e39500` samples through `141964580`, reconciles indexed +1b3c including a 32-count window, reads +26dc. Outer callback masks some failures | [Query](kernel-wddm/src/dxgk.rs#L6420) validates selection and reads last notified node fence. Compare hardware-ahead-of-interrupt, zero, equality, gap 31/32/33, wrap and reset. Preserve any untouched output on invalid paths. |
| Y06 | `140e3a193–1ed` advances global and per-lane serials. `140e3a3a5–3af` stores them separately from the OS fence. `141981e0f` reserves four sync records. Slots 1/2 are producer signal and progress, slot 0 has conditional completion use. Slot 3 remains unresolved | Port reserves lane sequences and caps notifications behind outstanding groups. Trace missing or reused producer, previous and extra sequence, target ownership, initial marker, serial wrap and omitted slot uses. Inspect numeric fetch_max versus wrapping comparisons at [submission](kernel-wddm/src/dxgk.rs#L5820) and [retirement](kernel-wddm/src/dxgk.rs#L4176). |
| Y07 | Stock engine-specific progress and notifications are reachable through separate callbacks. Full completion payload, lifetime and ordering remain open | [Port](kernel-wddm/src/dxgk.rs#L3690) synchronizes software notifications, filters aborted or duplicate fences, and uses the latest node engine for a safe completion. Compare out-of-order siblings, two queues, stale generation, missing callback, teardown and GSP asynchronous events during a synchronous exchange. |
| Y08 | SignalMonitoredFence `14188f9e0 → 14190dc60` requires the pointer at args+48, the [queue handle in the port layout](kernel-wddm/src/dxgk.rs#L898). Operation 0 uses paging and copies back fields. Operations 1/2 can initialize 0x590 private bytes and require more than ten DWORDs available. Other operations fail | [Port](kernel-wddm/src/dxgk.rs#L4575) tests 32-byte space, writes a fixed packet or CPU value and also advances software state. No matching operation dispatch is evident. Test 31/32/40/43/44 bytes, invalid operation, both address types and no target. Check side effects on every return. |
| Y09 | `140e1ea30 → 140e1ebd0` selects by context +e24 and capability second-QWORD bit 26. Modes 1/2 emit 32 or 36 bytes, modes 3/4 emit 28. Legacy value width is 32, newer width 64. Ending on a page boundary adds eight zero bytes at `14190de9d–def7` | Port writes both value halves into one 32-byte form and advances the pointer by eight words. Compare full emitted shape, value above 2³²−1, padding, cursor, consumed size and visibility to a waiting queue. Distinguish operation number from emitter mode. |
| Y10 | C05 uses a queue-owned submission path. Stock queue exhaustion behavior still needs a matching workload | [Pending insertion](src/nvidia/src/wddm_state.rs#L1741) returns silently if no slot is available. [Signaling](src/nvidia/src/wddm_state.rs#L1806) uses a software timeline. Check capacity, delivery consumer, event loss, ordering across queues, 32-bit truncation and cleanup at device removal. |

### Preemption, timeout and restart

| ID | Stock [D] | 2467 and acceptance test |
|---|---|---|
| Y11 | `140de1510` tests +f10 and +476c. One branch uses +340 → `140e2ce00`. Another reaches `140df5430 → 140e2d410` with pending/requested/completed state per 8×node+engine, direct +28 or deferred dispatch. The ring has 496 records of stride 0x70 and a collision return C0000017 internally. Outer callback returns success | [Preemption](kernel-wddm/src/dxgk.rs#L5903) has one pending ID and engine per node, waits for boundary/empty or notifies immediately, returns mapped status. Test back-to-back requests, idle, busy, simultaneous lanes, collision, cancellation and reset. Measure actual interruption and resumption. |
| Y12 | QueryDependentEngineGroup `141884820` obtains +378 then +30. QueryEngineStatus `1418849c0` guards +378 then +38 and can absorb failures | [Port](kernel-wddm/src/dxgk.rs#L2579) supplies a self-only group and writes responsive. See [group masks and progress checks](#engine-groups-and-recovery). Test sibling stall, unrelated work, invalid engine and recovery with the complete 64-bit mask. |
| Y13 | ResetEngine `1418875b0 → 1418a3790` invokes +40 with a result flag and returns delegate status | [Port](kernel-wddm/src/dxgk.rs#L2601) writes submitted values into CPU-visible semaphores and advances node counters. Engine choice does not isolate the aborted channels. Test abort boundary, stale DMA after reset, surviving queue progress, LastAbortedFenceId and hardware reinitialization. |
| Y14 | ResetHwEngine `14188e440` checks type, subtype, arguments and +378 before guarded +48. ResumeHwEngine is separate (S13). ResetDevice `1400bd900 → 140df5460 → 140df8430` conditionally calls `1400ed660` | [Hardware reset](kernel-wddm/src/dxgk.rs#L6604) invokes generic core timeout reset and returns success for accepted arguments. [ResetDevice](kernel-wddm/src/dxgk.rs#L2578) is empty. Check quiesce, reset scope, per-engine reconstruction and first independent post-reset completion. |
| Y15 | ResetFromTimeout `1418878c0` tests +476c before and after `1418a3820`, can call `14196e950` and override failure. Restart `141887b90` can skip `1418a3890` or absorb failure when the flag clears | [Port](kernel-wddm/src/dxgk.rs#L6337) clears pending preemptions, advances outstanding semaphores/notifications and delegates to core state. Restart directly delegates. Check pending work disposal, queue generation, surviving resources, display, callback status, diagnostics and restart failure. |

**Exit test** — compare a causal sequence of submit, publish, engine progress, interrupt, DPC, notification and query per lane. A preemption must retain its own ID. An abort must retain its own outcome. Include page faults, device-removed, stale notifications, wrap, D3 entry and shutdown as distinct terminal cases. Model faults offline before any isolated VM test.

## 5. Power management

**Keep four questions separate.** What did Windows request, what policy did the driver select, what did RM or firmware acknowledge, and what clocks, energy use and state did the GPU actually reach? A constant frequency field can hide a real transition. A changing sample cannot prove who requested it. The current evidence establishes code paths and inconsistent reporting. Whether the 5090 spends gameplay in a lower performance state remains open.

### Clocks, limits and reported performance

| ID | 621.01 evidence | 2467 and next check |
|---|---|---|
| P01 | [Clock resolver](analysis/closed-driver-621/wddm-submission-audit.md#clock-sources-and-write-order) `14194e550` transposes three 0x18 records for domains 1, 4 and 8. It can use cached records, a fenced snapshot, or direct 20801037 / 20809004. 20809009, 20809064 and 20809001 supply masks, maps and scaling | [Private writer](src/nvidia/src/rmapi/mod.rs#L1458) uses fixed values in A01. Reconstruct cache publishing, validity, age, missing domains, factor/100 rounding and error clearing. Compare warm and cold reads with input +14 clear and set. |
| P02 | [VM] A02 stock kHz triples were 3090000/14001000/3090000, 3090000/13801000/3090000, 2422000/14001000/600000. [D] 2080a0a7 selects performance records, two 2080a028 responses and 2080a026 or fallback feed the rows | Port leaves nine words zero. Test the last eligible record, partial masks, fallback, units and resolver failure even when its outer status is success. Exact limit and default labels remain open. |
| P03 | `1419551f0` and `141953090` resolve node and adapter performance data. Maxima have distinct sources. Temperature, power and fan sources need separate provenance | [Port](kernel-wddm/src/dxgk.rs#L2882) repeats 2407 MHz for node current/max/OC and 14000 MHz for memory. Fan field 0 and power field 73 are fixed. Temperature can come from GSP and otherwise starts at zero. Check units and absence flags. Compare perf caps, bandwidth, fan and thermal limits against actual sensors. |
| P04 | Stock telemetry paths in P01 coexist with RM/NVML queries. Trace which caller asks for each domain and whether it sees a cached value | [Escape](kernel-wddm/src/dxgk.rs#L6132) and [admin](kernel-wddm/src/admin.rs#L445) synthesize clock lists. [RM core](src/nvidia/src/rmapi/controls.rs#L1155) returns P0 mask 1 and [telemetry](src/nvidia/src/rmapi/mod.rs#L784) includes constant 42000 mW and P-state 0. Determine live routing before treating any such values as observations. |
| P05 | P12–P14 show active control paths. The stock equivalents of every public limit and boost request have yet to be followed | [Core controls](src/nvidia/src/rmapi/controls.rs#L1305) can return OK after a size check for 2080e0af and 2080a0a4. Trace actual caller, forwarding, reply and state. Check clocks, thermal, power, residency and utilization independently. [Counter calibration](kernel-wddm/src/dxgk.rs#L6674) measures time correlation only. |

### Device power, component power and policy

[D] The stock adapter constructor at `1418a3a36/47` installs table `140e98a20`. Its +198 target is `14194bf40`. This resolves a concrete route beyond the WDDM wrapper. The [2467 callback](kernel-wddm/src/dxgk.rs#L2558) logs UID and action and passes the state to a [validated assignment](src/nvidia/src/wddm_state.rs#L1571). The [separate RTD3 model](src/nvidia/src/gpu/rtd3_pm.rs) has preservation logic. No corresponding link from this callback was found.

| ID | Stock behavior absent or materially different on the inspected route | Compare before implementing |
|---|---|---|
| P06 | `14197cc70 → 1418a38c0 → 14194bf40` checks context, states 1–4 and type. With +3b6c bit 3 and capability bit 1 clear, actions 2/3 can return C00002C2/C0000411 before bus preparation. `141936a70` conditionally updates PCI command state and checks exact completion | Original and translated state, action, guard lifetime, permitted bus preparation, short result, UID 0 skip, FFFFFFFF adapter path and child +1d8 → +3b0. Test these branches offline. |
| P07 | `14194c079–162` maps D0/1/2 to internal 1/2/3. D3 selects 5 for hibernate, 6 for shutdown family and 4 otherwise. `14194c27d` forwards action via +3b8 | Verify system sleep, idle, hibernate, shutdown, restart, repeated state and child-only requests separately. Retain action-specific error handling. |
| P08 | On D0 `14194c2cd–631` restores according to prior state, normally through `141898510`. +110 → `140dfaff0` calls `1400e58e0` and sets +c2c bit 3 even on lower failure. Publishes previous/current and +250/+254 before later notifications | Check component and display callbacks, restoration of memory, channels, mappings, interrupts and the first post-resume workload. Include the specialized early +1b8(2) path and lower failure. |
| P09 | States 2–5 at `14194c636–8f6` notify subsystems, use +118 → `140dfafb0` to conditionally invoke `1400e56d0` and clear bit 3, then commit state **before** the lower operation. State 6 at `14194c8fb` commits **after** it | Verify drain, memory preservation, prior-state consistency and failure behavior independently for each transition. Internal fields +1990 through +19a0 select the lower codes. See [initial values and offline checks](#adapter-power-selectors). |
| P10 | Generic +1c0 → `1418973c0` checks +c2c mask 0x60 and calls `1400e7310` with selected code, +4618 and +254. Lower codes 1, 2/8, 4/400, 10 and 200 take different restoration or suspension branches. Additional codes reach conditional 730295. A false lower result can still yield dispatcher success | Separate state publication, acknowledgement and physical completion. Use the [transition results](#device-power-transition-results) to follow `14012cfa0`, `14012cee0`, `14012c5a0`, `140123190`, `1400f8280` and `14012c500` through the active GB202 branch. Record outstanding synchronization and failure without assuming rollback. |
| P11 | With manager +ba8, +1181 set and mode 7–10, `140de5290` can replace the generic operation. Conditional 2080133b then 2080270d per selected target, completion checks and recovery through `141891f40` | Establish effective mode, target set, firmware result and cleanup. The separate 2080240b branch in `140e414a0` has additional gates. Activation is unproved. |
| P12 | Stable power `141889250` checks adapter and global `1413bbca0`. Enable `14194b8f0` and disable `14194b740` use 2080206f through `140e33f10` per target. Enable sets +be6c first and clears on failure. Disable clears after success. Both stop at first failure | [SetStablePowerState](kernel-wddm/src/dxgk.rs#L6699) is empty. Model enable/disable, idempotence, partial failure and adapter teardown. Track the resulting policy and steady-state clocks separately from the request. |
| P13 | `14194b210` queries system power source, propagates to +ba8 and issues 2080205b per target, continuing after individual failures | No comparable propagation found on the inspected port route. Compare AC/battery/unknown with equivalent firmware and board policy in a model, including failed source query and multiple targets. |
| P14 | NotifyAcpiEvent `14197b470 → 14189c2e0` filters and normalizes through `141898a30/14189c3a0`. Type 2 events 1 and 4 can reach +5d0, ef reaches +5d8, type 3 event 77 reaches +5b0. Failure can preserve caller flags | [Port](kernel-wddm/src/dxgk.rs#L6701) clears supplied flags and returns success. Trace consumed events, source changes, wake, child/topology and thermal notifications. Resolve type 1 table separately. |
| P15 | QAI 6 `141955880` starts at zero and conditionally initializes the manager, then queries dynamic count. QAI 7 `1419555e0` clears 0x150 bytes. Disabled success differs from enabled low-16-bit index validation and copy from entry +58 | [Port](kernel-wddm/src/dxgk.rs#L2736) advertises zero and always rejects component info. Check predicate `140df8260`, count, descriptor contents, invalid index, absent provider and initialization failure. See [component construction](#power-component-construction). Stock active component count is unknown. |
| P16 | SetPowerComponentFState `140e49070 → 140e2ea70` gates on capability and manager, bounds index, checks signed state below 2, calls +48. Internal unsupported can become C000000D | Missing callback. Verify capability-disabled, invalid index, F0/F1 and backend status handling. Compare the [record update](#power-manager-queue-selection-and-components) with component activity around queue work and idle. |
| P17 | PowerRuntimeControlRequest `14197b9c0 → 1418afd00` uses the same manager. Three GUIDs at `140e792e0/f0/d0` select +18(1) after predicate, +28 or +20. Unknown can succeed without dispatch. Missing manager yields C000009A | Missing callback. Follow the [three control paths](#power-manager-queue-selection-and-components) and compare enabled/disabled side effects, output length and no-write success. |
| P18 | SetPowerPState `14197cc40` has diagnostics and unconditional success in this image | Missing registration. Keep distinct from P12 and device transitions. Follow real clock governor inputs, client activity, requested versus effective P-state, idle timeout, firmware policy, limits, thermal response and throttling. Direct governor equivalence remains open. |

### Prove physical behavior

1. For each installed driver record board, VBIOS, firmware, OS power plan, effective scheduling mode, display, ambient/starting temperature and workload. Hold clocks and limits at the same normal policy for both. Store the origin, unit, sample age and availability for every observable.
2. Align an idle baseline, workload start, sustained GPU load, queue starvation, idle return and ordinary resume with the WDDM and RM timeline. Use independent read-only telemetry where available. Correlate engine activity, actual clock domains, performance state, board power, temperatures, throttle reasons and completion latency. Treat data coming from the port's own fixed responses as synthetic.
3. Bound measurement overhead with instrumentation-off controls. Compare distributions and transition delays over repeated runs. If physical clocks or residency are unavailable, mark them unobserved. A successful command or a different FPS cannot establish a power transition.

## 6. Whole-driver sweep

**Scope and current limit** — the object of this inventory is the Windows 621.01 x64 KMD and the matching 2467 checkout. The same UMD, OS and firmware are external participants. Preserve the actual UMD and firmware identities in every run. Other releases, TCC, GPUs and OS builds need separate evidence. Tables below cover the indexed interfaces. Full semantic comparison of all reachable behavior is still open. Linked 621.47 and 582.78 studies are leads only. Re-establish every such comparison on 621.01.

[Callback matrix](#callback-matrix) · [Constant callbacks](#constant-callbacks) · [Stock-only callbacks](#stock-only-callbacks) · [Adapter queries](#adapter-queries) · [Escape inventory](#escape-inventory) · [Second pass](#second-pass-through-shared-callbacks) · [Extended coverage and 83 residual RVAs](#second-image-coverage-pass) · [Third pass](#third-pass-through-the-83-residual-routines) · [Remaining work](#remaining-work-by-subsystem) · [Verification order](#verification-order)

### Image coverage

[A] Guest Codex used REA to verify the PE identity and selected primary and chained ranges. A separate offline pass indexed the entire exception directory of that same image. It grouped **82,512 unwind records into 41,330 primary ranges and 41,182 chained records**. These are compiler metadata counts. Leaf functions without unwind entries, alternate entries, tables and dynamically installed methods require additional discovery.

[D] For each primary, merge contiguous fragments in address order, decode x64 instructions from each start until the end or first undecodable instruction, and follow direct immediate CALL/JMP destinations in other indexed ranges. Map each destination back to its primary. Counts are cumulative. This is a way to find work still needing inspection. There is no implication that Windows executed these edges.

| Candidate roots added | Distinct indexed roots so far | Primaries in direct closure | Primaries outside closure | Indirect call/jump sites inside closure |
|---|---:|---:|---:|---:|
| WDDM initializer, resolved 621.01 targets | 147 | 3,563 | 37,767 | 8,702 |
| Family +08 and nonzero-ID descriptor +28 targets | 218 | 3,950 | 37,380 | 10,031 |
| PE entry and non-forwarded exports | 219 | 4,094 | 37,236 | 10,297 |
| Concrete adapter table `140e98a20`, slots +0 through +378 | 292 | 5,589 | 35,741 | 14,096 |

Across all primary ranges this first pass counted 18,532,432 bytes in scope, 74,266 indirect sites and 83,342 immediate call/jump sites landing outside the indexed ranges. It left 74,411 bytes undecoded across 1,115 partial ranges. Counts can include thunks, compiler helpers and embedded data. In particular, indirect dispatch can hide an entire subsystem. Four WDDM targets were outside the unwind index, including Escape, which tail-jumps at `1418803b3`. The direct closure deliberately leaves those edges unresolved. Manual inspection of such paths is recorded separately.

**Sweep procedure** — assign a permanent key of image hash and entry RVA to each routine, then a key for each branch with distinct writes, return or ownership. Extend roots with leaf thunks, constructor-installed services, registration callbacks, workers, timers, power callbacks, GSP events and shared jump tables. Attribute each edge to a concrete adapter type, version, feature and lifecycle. Revisit each remaining range as reached, non-GB202 with predicate evidence, compiler/runtime, data or unresolved. A direct-closure count cannot be used as a completion percentage.

### Callback matrix

[A/V] The [WDK and five-build source inventory](analysis/closed-driver-621/wddm-callback-inventory.csv) provides the stock stores and aliases. [Assignment checking](tools/check_wddm_callbacks.py) passed on all 101 current Rust registrations. Version at +000 is scalar. The following 192 eight-byte positions span +008 through +600, including reserved positions.

| Registration comparison | WDDM 2.6 prefix | Later positions | All |
|---|---:|---:|---:|
| Both, including conditional stock stores | 98 | 1 | 99 |
| Stock store only | 29 | 23 | 52 |
| Rust assignment only | 2 | 0 | 2 |
| Neither seen | 23 | 16 | 39 |
| Total | 152 | 40 | 192 |

Stock has 146 ordinary stores and five conditional ones in the [audited initializer](analysis/closed-driver-621/wddm-submission-audit.md#scope-and-method-a-d-v) at `1461e4e20`. `both*` indicates a conditional stock store. **stock** means a missing Rust registration, **port** means no matching stock store seen and **unseen** leaves both open. The port selects interface 0xb004 at [initialization](kernel-wddm/src/dxgk.rs#L1511). ControlInterrupt3 is assigned beyond the 2.6 prefix. Check the effective table length before expecting invocation. Stock and Rust storing the same slot proves only structural coverage.

The four literal Rust body classes describe the complete executable body after removing comments. **review** means any other body, including wrappers that validate arguments then return success. Direct targets count distinct other indexed primaries from the stock callback's own body, indirect sites count its indirect calls and jumps. A dash means no indexed entry or no applicable side. Neither count measures useful work.

| Offset | WDK field | Comparison | Stock VA | Rust body | Direct targets | Indirect sites |
|---|---|---|---|---|---:|---:|
| `0x008` | AddDevice | both | `14197a1a0` | [review](kernel-wddm/src/dxgk.rs#L1798) | 5 | 0 |
| `0x010` | StartDevice | both | `14197d210` | [review](kernel-wddm/src/dxgk.rs#L1845) | 7 | 0 |
| `0x018` | StopDevice | both | `14197d610` | [review](kernel-wddm/src/dxgk.rs#L2232) | 8 | 0 |
| `0x020` | RemoveDevice | both | `14197ca30` | [review](kernel-wddm/src/dxgk.rs#L2267) | 4 | 0 |
| `0x028` | DispatchIoRequest | both | `14197a4d0` | [unsupported](kernel-wddm/src/dxgk.rs#L2294) | 4 | 0 |
| `0x030` | InterruptRoutine | both | `1400bd740` | [zero](kernel-wddm/src/dxgk.rs#L6304) | 3 | 0 |
| `0x038` | DpcRoutine | both | `1400bd4a0` | [review](kernel-wddm/src/dxgk.rs#L6317) | 1 | 0 |
| `0x040` | QueryChildRelations | both | `14197bcf0` | [review](kernel-wddm/src/dxgk.rs#L2302) | 4 | 0 |
| `0x048` | QueryChildStatus | both | `14197c030` | [review](kernel-wddm/src/dxgk.rs#L2336) | 5 | 0 |
| `0x050` | QueryDeviceDescriptor | both | `14197c3f0` | [review](kernel-wddm/src/dxgk.rs#L2356) | 4 | 0 |
| `0x058` | SetPowerState | both | `14197cc70` | [review](kernel-wddm/src/dxgk.rs#L2558) | 7 | 0 |
| `0x060` | NotifyAcpiEvent | both | `14197b470` | [review](kernel-wddm/src/dxgk.rs#L6701) | 9 | 2 |
| `0x068` | ResetDevice | both | `1400bd900` | [empty](kernel-wddm/src/dxgk.rs#L2578) | 4 | 0 |
| `0x070` | Unload | both | `14197d8e0` | [review](kernel-wddm/src/dxgk.rs#L2655) | 23 | 5 |
| `0x078` | QueryInterface | both | `14197c7a0` | [unsupported](kernel-wddm/src/dxgk.rs#L6716) | 3 | 0 |
| `0x080` | ControlEtwLogging | both | `14197a3b0` | [empty](kernel-wddm/src/dxgk.rs#L6723) | 2 | 0 |
| `0x088` | QueryAdapterInfo | both | `141883db0` | [review](kernel-wddm/src/dxgk.rs#L2661) | 3 | 0 |
| `0x090` | CreateDevice | both | `14187d770` | [review](kernel-wddm/src/dxgk.rs#L3220) | 4 | 0 |
| `0x098` | CreateAllocation | both | `14187cf60` | [review](kernel-wddm/src/dxgk.rs#L3283) | 5 | 0 |
| `0x0a0` | DestroyAllocation | both | `14187e710` | [review](kernel-wddm/src/dxgk.rs#L3471) | 3 | 0 |
| `0x0a8` | DescribeAllocation | both | `14187e4b0` | [review](kernel-wddm/src/dxgk.rs#L3493) | 4 | 0 |
| `0x0b0` | GetStandardAllocationDriverData | both | `141881a70` | [review](kernel-wddm/src/dxgk.rs#L4686) | 6 | 0 |
| `0x0b8` | AcquireSwizzlingRange | both | `14187a600` | [unsupported](kernel-wddm/src/dxgk.rs#L6383) | — | — |
| `0x0c0` | ReleaseSwizzlingRange | both | `1418864f0` | [success](kernel-wddm/src/dxgk.rs#L6390) | — | — |
| `0x0c8` | Patch | both | `141883060` | [success](kernel-wddm/src/dxgk.rs#L6397) | — | — |
| `0x0d0` | SubmitCommand | both | `140de23a0` | [review](kernel-wddm/src/dxgk.rs#L5423) | 5 | 6 |
| `0x0d8` | PreemptCommand | both | `140de1510` | [review](kernel-wddm/src/dxgk.rs#L5903) | 5 | 1 |
| `0x0e0` | BuildPagingBuffer | both | `14187a710` | [review](kernel-wddm/src/dxgk.rs#L5162) | 7 | 2 |
| `0x0e8` | SetPalette | both | `141887eb0` | [success](kernel-wddm/src/dxgk.rs#L6401) | 5 | 2 |
| `0x0f0` | SetPointerPosition | both | `141888370` | [success](kernel-wddm/src/dxgk.rs#L6405) | 5 | 2 |
| `0x0f8` | SetPointerShape | both | `1418888c0` | [success](kernel-wddm/src/dxgk.rs#L6412) | 4 | 2 |
| `0x100` | ResetFromTimeout | both | `1418878c0` | [review](kernel-wddm/src/dxgk.rs#L6337) | 6 | 0 |
| `0x108` | RestartFromTimeout | both | `141887b90` | [review](kernel-wddm/src/dxgk.rs#L6372) | 4 | 0 |
| `0x110` | Escape | both | `1418803b0` | [review](kernel-wddm/src/dxgk.rs#L5973) | — | — |
| `0x118` | CollectDbgInfo | both | `14187b4c0` | [success](kernel-wddm/src/dxgk.rs#L6416) | 3 | 0 |
| `0x120` | QueryCurrentFence | both | `141884550` | [review](kernel-wddm/src/dxgk.rs#L6420) | 4 | 0 |
| `0x128` | IsSupportedVidPn | both | `141881d70` | [review](kernel-wddm/src/dxgk.rs#L2393) | 4 | 2 |
| `0x130` | RecommendFunctionalVidPn | both | `141885090` | [review](kernel-wddm/src/dxgk.rs#L2382) | 5 | 2 |
| `0x138` | EnumVidPnCofuncModality | both | `14187fdb0` | [review](kernel-wddm/src/dxgk.rs#L2415) | 4 | 2 |
| `0x140` | SetVidPnSourceAddress | both | `140de17f0` | [review](kernel-wddm/src/dxgk.rs#L2425) | 4 | 10 |
| `0x148` | SetVidPnSourceVisibility | both | `14188b2d0` | [review](kernel-wddm/src/dxgk.rs#L2463) | 5 | 2 |
| `0x150` | CommitVidPn | both | `14187bcd0` | [review](kernel-wddm/src/dxgk.rs#L2480) | 1 | 0 |
| `0x158` | UpdateActiveVidPnPresentPath | both | `14188c600` | [review](kernel-wddm/src/dxgk.rs#L2492) | 4 | 2 |
| `0x160` | RecommendMonitorModes | both* | `141885630` | [review](kernel-wddm/src/dxgk.rs#L2405) | 5 | 2 |
| `0x168` | RecommendVidPnTopology | both* | `141885b30` | [success](kernel-wddm/src/dxgk.rs#L6437) | 3 | 2 |
| `0x170` | GetScanLine | both | `141881590` | [review](kernel-wddm/src/dxgk.rs#L2502) | 5 | 2 |
| `0x178` | StopCapture | both | `14188be40` | [success](kernel-wddm/src/dxgk.rs#L6725) | 6 | 0 |
| `0x180` | ControlInterrupt | both | `14187be00` | [review](kernel-wddm/src/dxgk.rs#L5950) | 3 | 2 |
| `0x188` | CreateOverlay | stock | `14187daa0` | — | 3 | 0 |
| `0x190` | DestroyDevice | both | `14187ebd0` | [review](kernel-wddm/src/dxgk.rs#L3269) | 4 | 1 |
| `0x198` | OpenAllocation | both | `141882b70` | [review](kernel-wddm/src/dxgk.rs#L3523) | 4 | 2 |
| `0x1a0` | CloseAllocation | both | `14187b270` | [success](kernel-wddm/src/dxgk.rs#L6444) | 3 | 2 |
| `0x1a8` | Render | both | `141886500` | [review](kernel-wddm/src/dxgk.rs#L3574) | 4 | 14 |
| `0x1b0` | Present | both | `141883530` | [review](kernel-wddm/src/dxgk.rs#L3581) | 4 | 17 |
| `0x1b8` | UpdateOverlay | stock | `14188cf20` | — | 3 | 0 |
| `0x1c0` | FlipOverlay | stock | `1418806b0` | — | 3 | 0 |
| `0x1c8` | DestroyOverlay | stock | `14187ee20` | — | 3 | 0 |
| `0x1d0` | CreateContext | both | `14187d360` | [review](kernel-wddm/src/dxgk.rs#L4867) | 4 | 2 |
| `0x1d8` | DestroyContext | both | `14187e960` | [review](kernel-wddm/src/dxgk.rs#L4988) | 3 | 2 |
| `0x1e0` | LinkDevice | stock | `14197b1d0` | — | 4 | 0 |
| `0x1e8` | SetDisplayPrivateDriverFormat | unseen | — | — | — | — |
| `0x1f0` | DescribePageTable | unseen | — | — | — | — |
| `0x1f8` | UpdatePageTable | unseen | — | — | — | — |
| `0x200` | UpdatePageDirectory | unseen | — | — | — | — |
| `0x208` | MovePageDirectory | unseen | — | — | — | — |
| `0x210` | SubmitRender | unseen | — | — | — | — |
| `0x218` | CreateAllocation2 | unseen | — | — | — | — |
| `0x220` | RenderKm | stock | `1418870f0` | — | 8 | 6 |
| `0x228` | Reserved | unseen | — | — | — | — |
| `0x230` | QueryVidPnHWCapability | both | `141884c60` | [review](kernel-wddm/src/dxgk.rs#L6448) | 7 | 0 |
| `0x238` | SetPowerComponentFState | stock | `140e49070` | — | 3 | 0 |
| `0x240` | QueryDependentEngineGroup | both | `141884820` | [review](kernel-wddm/src/dxgk.rs#L2579) | 3 | 2 |
| `0x248` | QueryEngineStatus | both | `1418849c0` | [review](kernel-wddm/src/dxgk.rs#L2590) | 6 | 2 |
| `0x250` | ResetEngine | both | `1418875b0` | [review](kernel-wddm/src/dxgk.rs#L2601) | 5 | 0 |
| `0x258` | StopDeviceAndReleasePostDisplayOwnership | both | `1418860a0` | [review](kernel-wddm/src/dxgk.rs#L6456) | 5 | 3 |
| `0x260` | SystemDisplayEnable | both | `140de2be0` | [unsupported](kernel-wddm/src/dxgk.rs#L6470) | 5 | 0 |
| `0x268` | SystemDisplayWrite | both | `140de2f00` | [empty](kernel-wddm/src/dxgk.rs#L6481) | 0 | 2 |
| `0x270` | CancelCommand | unseen | — | — | — | — |
| `0x278` | GetChildContainerId | stock | `14197a730` | — | 3 | 2 |
| `0x280` | PowerRuntimeControlRequest | stock | `14197b9c0` | — | 4 | 0 |
| `0x288` | SetVidPnSourceAddressWithMultiPlaneOverlay | unseen | — | — | — | — |
| `0x290` | NotifySurpriseRemoval | both | `141882920` | [review](kernel-wddm/src/dxgk.rs#L6492) | 5 | 0 |
| `0x298` | GetNodeMetadata | both | `141880c40` | [review](kernel-wddm/src/dxgk.rs#L6502) | 3 | 0 |
| `0x2a0` | SetPowerPState | stock | `14197cc40` | — | 2 | 0 |
| `0x2a8` | ControlInterrupt2 | both | `14187c2a0` | [review](kernel-wddm/src/dxgk.rs#L2522) | 3 | 2 |
| `0x2b0` | CheckMultiPlaneOverlaySupport | unseen | — | — | — | — |
| `0x2b8` | CalibrateGpuClock | both | `140de0f60` | [review](kernel-wddm/src/dxgk.rs#L6674) | 2 | 0 |
| `0x2c0` | FormatHistoryBuffer | both | `140de1250` | [review](kernel-wddm/src/dxgk.rs#L6753) | 2 | 1 |
| `0x2c8` | RenderGdi | stock | `141886bd0` | — | 8 | 6 |
| `0x2d0` | SubmitCommandVirtual | both | `140de27e0` | [review](kernel-wddm/src/dxgk.rs#L5491) | 4 | 2 |
| `0x2d8` | SetRootPageTable | both | `141888f10` | [review](kernel-wddm/src/dxgk.rs#L4357) | 4 | 5 |
| `0x2e0` | GetRootPageTableSize | both | `141881300` | [review](kernel-wddm/src/dxgk.rs#L3672) | 5 | 3 |
| `0x2e8` | MapCpuHostAperture | both | `141882320` | [review](kernel-wddm/src/dxgk.rs#L4437) | 5 | 3 |
| `0x2f0` | UnmapCpuHostAperture | both | `14188c260` | [review](kernel-wddm/src/dxgk.rs#L4460) | 5 | 3 |
| `0x2f8` | CheckMultiPlaneOverlaySupport2 | unseen | — | — | — | — |
| `0x300` | CreateProcess | both | `14187dfa0` | [review](kernel-wddm/src/dxgk.rs#L3613) | 4 | 0 |
| `0x308` | DestroyProcess | both | `14187f1f0` | [review](kernel-wddm/src/dxgk.rs#L3655) | 3 | 0 |
| `0x310` | SetVidPnSourceAddressWithMultiPlaneOverlay2 | unseen | — | — | — | — |
| `0x318` | Reserved1 | unseen | — | — | — | — |
| `0x320` | Reserved2 | unseen | — | — | — | — |
| `0x328` | PowerRuntimeSetDeviceHandle | unseen | — | — | — | — |
| `0x330` | SetStablePowerState | both | `141889250` | [empty](kernel-wddm/src/dxgk.rs#L6699) | 6 | 0 |
| `0x338` | SetVideoProtectedRegion | both | `14188b890` | [unsupported](kernel-wddm/src/dxgk.rs#L6778) | 5 | 0 |
| `0x340` | CheckMultiPlaneOverlaySupport3 | both | `14187adf0` | [review](kernel-wddm/src/dxgk.rs#L6785) | 5 | 3 |
| `0x348` | SetVidPnSourceAddressWithMultiPlaneOverlay3 | both | `140de1d90` | [review](kernel-wddm/src/dxgk.rs#L2444) | 5 | 10 |
| `0x350` | PostMultiPlaneOverlayPresent | both | `141883070` | [success](kernel-wddm/src/dxgk.rs#L6796) | 5 | 3 |
| `0x358` | ValidateUpdateAllocationProperty | unseen | — | — | — | — |
| `0x360` | ControlModeBehavior | stock | `14187cbf0` | — | 3 | 2 |
| `0x368` | UpdateMonitorLinkInfo | stock | `14188cc00` | — | 3 | 2 |
| `0x370` | CreateHwContext | port | — | [review](kernel-wddm/src/dxgk.rs#L6540) | — | — |
| `0x378` | DestroyHwContext | port | — | [review](kernel-wddm/src/dxgk.rs#L6590) | — | — |
| `0x380` | CreateHwQueue | both | `14188d5c0` | [review](kernel-wddm/src/dxgk.rs#L4481) | 7 | 2 |
| `0x388` | DestroyHwQueue | both | `14188db60` | [review](kernel-wddm/src/dxgk.rs#L4525) | 6 | 2 |
| `0x390` | SubmitCommandToHwQueue | both | `140de3d00` | [review](kernel-wddm/src/dxgk.rs#L4539) | 5 | 1 |
| `0x398` | SwitchToHwContextList | unseen | — | — | — | — |
| `0x3a0` | ResetHwEngine | both | `14188e440` | [review](kernel-wddm/src/dxgk.rs#L6604) | 6 | 2 |
| `0x3a8` | CreatePeriodicFrameNotification | both | `14187dbd0` | [unsupported](kernel-wddm/src/dxgk.rs#L6803) | 4 | 2 |
| `0x3b0` | DestroyPeriodicFrameNotification | both | `14187ef30` | [success](kernel-wddm/src/dxgk.rs#L6807) | 3 | 2 |
| `0x3b8` | SetTimingsFromVidPn | both* | `14188ab60` | [success](kernel-wddm/src/dxgk.rs#L6616) | 10 | 2 |
| `0x3c0` | SetTargetGamma | both | `14188a6d0` | [success](kernel-wddm/src/dxgk.rs#L6623) | 5 | 3 |
| `0x3c8` | SetTargetContentType | both | `14188a240` | [success](kernel-wddm/src/dxgk.rs#L6627) | 5 | 3 |
| `0x3d0` | SetTargetAnalogCopyProtection | both | `141889db0` | [success](kernel-wddm/src/dxgk.rs#L6634) | 5 | 3 |
| `0x3d8` | SetTargetAdjustedColorimetry | both | `141889440` | [success](kernel-wddm/src/dxgk.rs#L6641) | 5 | 3 |
| `0x3e0` | DisplayDetectControl | both* | `14187f690` | [success](kernel-wddm/src/dxgk.rs#L6649) | 5 | 2 |
| `0x3e8` | QueryConnectionChange | both* | `1418840a0` | [review](kernel-wddm/src/dxgk.rs#L6656) | 5 | 2 |
| `0x3f0` | ExchangePreStartInfo | both | `1418803c0` | [success](kernel-wddm/src/dxgk.rs#L6667) | 3 | 3 |
| `0x3f8` | GetMultiPlaneOverlayCaps | both | `1418807c0` | [review](kernel-wddm/src/dxgk.rs#L6820) | 5 | 3 |
| `0x400` | GetPostCompositionCaps | both | `141880e80` | [review](kernel-wddm/src/dxgk.rs#L6841) | 5 | 3 |
| `0x408` | UpdateHwContextState | unseen | — | — | — | — |
| `0x410` | CreateProtectedSession | stock | `14187e240` | — | 4 | 1 |
| `0x418` | DestroyProtectedSession | stock | `14187f420` | — | 4 | 1 |
| `0x420` | SetSchedulingLogBuffer | stock | `14188f790` | — | 4 | 0 |
| `0x428` | SetupPriorityBands | stock | `140de3bd0` | — | 5 | 4 |
| `0x430` | NotifyFocusPresent | stock | `140de3430` | — | 2 | 6 |
| `0x438` | SetContextSchedulingProperties | stock | `14188ef00` | — | 7 | 10 |
| `0x440` | SuspendContext | stock | `14188fd40` | — | 5 | 3 |
| `0x448` | ResumeContext | stock | `14188e750` | — | 5 | 3 |
| `0x450` | SetVirtualMachineData | stock | `14188bb80` | — | 5 | 0 |
| `0x458` | BeginExclusiveAccess | stock | `14187a610` | — | 4 | 0 |
| `0x460` | EndExclusiveAccess | stock | `14187fcb0` | — | 4 | 0 |
| `0x468` | QueryDiagnosticTypesSupport | unseen | — | — | — | — |
| `0x470` | ControlDiagnosticReporting | unseen | — | — | — | — |
| `0x478` | ResumeHwEngine | stock | `14188ea40` | — | 6 | 2 |
| `0x480` | SignalMonitoredFence | both | `14188f9e0` | [review](kernel-wddm/src/dxgk.rs#L4575) | 4 | 1 |
| `0x488` | PresentToHwQueue | both | `14188de30` | [review](kernel-wddm/src/dxgk.rs#L3603) | 4 | 4 |
| `0x490` | ValidateSubmitCommand | stock | `14188d030` | — | 3 | 0 |
| `0x498` | SetTargetAdjustedColorimetry2 | stock | `141889920` | — | 5 | 3 |
| `0x4a0` | SetTrackedWorkloadPowerLevel | unseen | — | — | — | — |
| `0x4a8` | SaveMemoryForHotUpdate | stock | `1400d8e60` | — | 6 | 1 |
| `0x4b0` | RestoreMemoryForHotUpdate | stock | `1400d8d10` | — | 4 | 2 |
| `0x4b8` | CollectDiagnosticInfo | both | `14187ba80` | [success](kernel-wddm/src/dxgk.rs#L6813) | 4 | 1 |
| `0x4c0` | Reserved3 | unseen | — | — | — | — |
| `0x4c8` | ControlInterrupt3 | both | `14187c720` | [review](kernel-wddm/src/dxgk.rs#L2543) | 3 | 4 |
| `0x4d0` | SetFlipQueueLogBuffer | stock | `14188f310` | — | 5 | 3 |
| `0x4d8` | UpdateFlipQueueLog | stock | `140de4050` | — | 4 | 3 |
| `0x4e0` | CancelQueuedFlips | unseen | — | — | — | — |
| `0x4e8` | SetInterruptTargetPresentId | stock | `140de3740` | — | 5 | 3 |
| `0x4f0` | SetAllocationBackingStore | stock | `14188ecb0` | — | 4 | 0 |
| `0x4f8` | CreateCpuEvent | stock | `14188d2b0` | — | 3 | 0 |
| `0x500` | DestroyCpuEvent | stock | `14188d880` | — | 3 | 0 |
| `0x508` | CancelFlips | stock | `140de2fa0` | — | 5 | 3 |
| `0x510` | CreateNativeFence | unseen | — | — | — | — |
| `0x518` | DestroyNativeFence | unseen | — | — | — | — |
| `0x520` | UpdateMonitoredValues | unseen | — | — | — | — |
| `0x528` | UpdateCurrentValuesFromCpu | unseen | — | — | — | — |
| `0x530` | CreateDoorbell | unseen | — | — | — | — |
| `0x538` | ConnectDoorbell | unseen | — | — | — | — |
| `0x540` | DisconnectDoorbell | unseen | — | — | — | — |
| `0x548` | DestroyDoorbell | unseen | — | — | — | — |
| `0x550` | NotifyWorkSubmission | unseen | — | — | — | — |
| `0x558` | Reserved4 | unseen | — | — | — | — |
| `0x560` | CreateMemoryBasis | stock | `1400d8100` | — | 3 | 1 |
| `0x568` | DestroyMemoryBasis | stock | `1400d8210` | — | 3 | 0 |
| `0x570` | StartDirtyTracking | stock | `1400d90a0` | — | 6 | 0 |
| `0x578` | StopDirtyTracking | stock | `1400d9260` | — | 4 | 0 |
| `0x580` | QueryDirtyBitData | stock | `1400d8850` | — | 7 | 0 |
| `0x588` | PrepareLiveMigration | stock | `1400d8570` | — | 3 | 1 |
| `0x590` | SaveImmutableMigrationData | stock | `1400d8e00` | — | 3 | 0 |
| `0x598` | SaveMutableMigrationData | stock | `1400d8f90` | — | 3 | 0 |
| `0x5a0` | EndLiveMigration | stock | `1400d8280` | — | 3 | 1 |
| `0x5a8` | RestoreImmutableMigrationData | stock | `1400d8cb0` | — | 3 | 0 |
| `0x5b0` | RestoreMutableMigrationData | stock | `1400d8da0` | — | 3 | 0 |
| `0x5b8` | WriteVirtualizedInterrupt | stock | `1400d93d0` | — | 3 | 1 |
| `0x5c0` | SetVirtualGpuResources2 | stock | `1400d9040` | — | 3 | 0 |
| `0x5c8` | SetVirtualFunctionPauseState | stock | `1400d8ff0` | — | 3 | 0 |
| `0x5d0` | OpenNativeFence | unseen | — | — | — | — |
| `0x5d8` | CloseNativeFence | unseen | — | — | — | — |
| `0x5e0` | SetNativeFenceLogBuffer | unseen | — | — | — | — |
| `0x5e8` | UpdateNativeFenceLogs | unseen | — | — | — | — |
| `0x5f0` | CollectDbgInfo2 | stock | `14187b7a0` | — | 3 | 0 |
| `0x5f8` | NotifyContextPriorityChange | stock | `1418826d0` | — | 3 | 0 |
| `0x600` | ResetDisplayEngine | unseen | — | — | — | — |

### Constant callbacks

[A/D] The Rust bodies include **19 success-only, six unsupported-only, four empty and one zero-only**. Of these 30, 27 have conditional work or dispatch on the observed stock implementation, two have different constant statuses and Patch is a matching success leaf. A functional branch in stock still needs an activation test. Y03, Y14 and P12 cover the ISR, ResetDevice and SetStablePowerState. C07 covers Patch. The other 26 comparisons follow. Use the callback offset as the stable key.

| Slot(s) | Stock work or result missing from that body | First comparison |
|---|---|---|
| 028 / 078 / 080 | `14197a581 → 1418a3550` forwards IO requests, `14197c875 → 1418a3750` forwards interfaces, `14197a445 → 140e26630` forwards ETW controls | Compare actual supported queries, outputs, passed status, enable/disable and shutdown. |
| 0b8 / 0c0 | AcquireSwizzlingRange returns C01E0108 at `14187a600`, Release returns C000000D at `1418864f0`. Port returns unsupported and success | Confirm exact status and no output mutation on both leaves. |
| 0e8 / 0f0 / 0f8 | Palette and pointer position/shape call display service +a0, +f0 and +f8 at `1418880ae`, `141888562` and `141888acd`. Shape failure can map to C0000017 | Check cursor visibility, shape, palette, source selection, gate-off success and output. |
| 118 / 4b8 | `14187b56a → 1418a32a0` and `14187bb20 → 1418a32d0` dispatch different diagnostic requests with different status filters | Verify returned diagnostic content, lengths, truncation and failure reporting with synthetic inputs. |
| 168 / 178 | `141885b65` can yield C01E031A before topology recommendation via +e8. StopCapture can call `141972b00` at `14188bfce` | Check monitor mode, services, empty topology and releasing capture state. |
| 1a0 | Device virtual +20 at `14187b326` closes allocations. The port [returns success](kernel-wddm/src/dxgk.rs#L6444) | Pair every open with a close, verify per-device references, shared reopen, delayed frees and subsequent residency. |
| 260 / 268 | `140de2d6a → 140df8720` forwards target and width/height/format outputs. `140de2f85` invokes display +108 with pixel data, stride and position | Test service availability and framebuffer output in a model. |
| 338 / 350 | `14188b9da → 1418b3e20` forwards region state. Post-overlay present at `141883213` uses +150 for version ≥2100h | Establish supported feature declarations, target lifetime, invalid state, output and status. Keep protected data out of traces. |
| 3a8 / 3b0 | Version ≥2200h, +6d0 at `14187dd62` and +6d8 at `14187f065` create and destroy periodic notifications | Verify returned identity, cadence, cancellation and teardown. |
| 3b8 / 3e0 / 3f0 | Timings via +170 at `14188adcd`, detect via +78 at `14187f889`, pre-start exchange via +68 at `14188049a` | See [timing transaction](#display-ownership-and-timing). Compare mode propagation, connection events, pre-start data, source and target states. |
| 3c0 / 3c8 / 3d0 / 3d8 | Version ≥2200h, service +178/+180/+188/+190 at `14188a863`, `14188a3d3`, `141889f43`, `1418895cd` | Compare target gamma, content type, analog protection support and colorimetry, including invalid target and unchanged outputs. |

### Adapter queries

[D] This table uses miniport **DXGKQAITYPE** numbers, distinct from the public KMT numbering. The [Rust enum](src/common/abi/src/wddm.rs) and [dispatcher](kernel-wddm/src/dxgk.rs#L2658) were compared with `141951fd0`, including early type 29, preliminary tables at `141952f9c/2fb0` and the 47 targets at `141952fd4`. Stock extracts an input DWORD for 11/13/15, the high WORD for 14, the low WORD for 42 and a low WORD from eight-byte input for 43–45. Treat adapter index, level and request version as separate inputs. Check type 14 against the port's low WORD selection before calling it a mismatch in the level field.

| Type(s) | 621.01 target suffix after `141952` and behavior | 2467 difference or open comparison |
|---|---|---|
| 0 | 228 selects compact 0x40d or full. For adapter types 4/5 the postpass clears a +189f bit and +cc8c | Port accepts three sizes including an older format. Verify adapter type in A30. B001–403 cover one full input. |
| 1 | 29c builds caps, filters by version and mode | Static baseline with selected dynamic fields. Reconcile S15, display, memory, paging, preemption and advertised but unimplemented paths. |
| 2 / 5 / 11 | 3b0 / 4a8 / 7ce use distinct segment routes | Shared [two-descriptor Segment4 writer](src/nvidia/src/rmapi/mod.rs#L1921). Compare layout, caller stride, budget, paging segment and coherent aperture relationship with the separately observed three-segment result. |
| 3 / 8 / 9 / 32 / 41 | f4e initialized C000000D on the audited dispatch | No matching enum arm, fallback NOT_SUPPORTED. 3 is reserved, 32 has no name in the inspected WDK. Check only applicable version contracts. |
| 4 / 28 / 31 | f4e C000000D | Port provides Segment4, zero-success and NOT_SUPPORTED respectively. |
| 6 / 7 | 817 / 831 dynamic component queries | P15. |
| 10 / 12 | 84b / 58d precision and memory state helpers | Local precision writer and zeroed memory state. Compare history across nodes and changes after residency pressure. |
| 13 / 14 / 15 | 6f0 / 6de / 59f adapter-specific MMU, page-table levels and physical caps | Local geometry and fixed 5/2/0xe with interface handle. Check selected adapter, levels, flags, page sizes, address width and invalid index. |
| 16 / 17 / 19 / 20 / 23 / 33 | 7e4 / 85d / 894 / a5f / a92 / b7f delegate to services | Constant display caps 3, unsupported descriptor queries, zero overrides and scanout. Check connected and absent displays. |
| 18 / 21 | 8c7 checks version ≥2200h and input then +280. 951 widens adapter +2c6c | Port returns zero data for UEFI ranges and save size. |
| 22 / 36 | 966 selects no-write success or exact 0x10 header and dynamic reserved ranges | Port clears output. Compare prefilled buffers, required sizes, count and per-adapter ownership. |
| 24–27 | ac5 / ad7 / ae9 / afb dedicated performance and version helpers | P01–P04 and version strings. |
| 29 | 016 bypasses main table. Calls `141939d40` with input or fallback 1052h and returns +d564 | Fixed 2600h. Compare negotiated version and all features depending on it. |
| 30 / 34 / 35 | b0d conditional bit 2 and cached result. bb2 chooses 40/47/49-bit mask. c5e selects low bits 5 or 0 | Fixed 3, 49-bit mask and zero IOMMU flags. |
| 37 / 38 | cdd requires feature bit 17 for stride 8. d07 requires bit 21 and can succeed without a write | Port reports stride 8 and zero-success. Neither initializer shows native fence create/destroy. Verify effective exposure. |
| 39 / 40 | c9e / cb6 check +c628, flags 3 and +c62c when active | Zero-success and unconditional NOT_IMPLEMENTED. Disabled no-write behavior needs separate comparison. |
| 42 / 43 / 45 | d27 / d6b / f11 gated, eight-byte expectation, dynamic paging data, segment count and zero MMU count | Local paging constants, segment count 3 and MMU count 0 with different accepted sizes. |
| 44 / 46 | db4 converts 0x58-stride descriptors via `141955a00`. f3d leaves C000000D | Clears Segment5 output. QueryMmus returns success. Compare contents even when counts happen to agree. |
| 47 and higher | Outside the audited main switch. WDK 28000 names 47 as 64BITONLYCAPS | Outside the current Rust enum. Check negotiated interface and default return paths. |

For every applicable type test valid, short, empty, repeated and unsupported requests in an offline model. Separately record returned status, written offsets, retained input, required sizes and dependent capability changes. A zero-filled output and a successful no-write result can appear identical with a zeroed caller buffer.

### Stock-only callbacks

[D] The 52 **stock** rows in the matrix split into **39 with functional branches and 13 limited to validation, diagnostics or a fixed result** in the inspected wrappers. This classification concerns the outer code. The selected interface may never invoke some of it. In particular, absent conditional work, unsupported behavior and a missing registration are three different findings.

| Slots | Work performed in stock | Verify on the applicable interface |
|---|---|---|
| 188 / 1b8 / 1c0 / 1c8 | Legacy overlay create, update and flip return C000000D. Destroy returns success. Diagnostic paths only | Compare return and fallback selection before implementing any operation. |
| 1e0 / 278 | LinkDevice calls `1418a3680`. Child container ID can substitute an adapter before display service +b0 | Linked devices, child mapping, output identity, empty or missing child and downstream status. |
| 220 / 2c8 | RenderKm and RenderGdi dispatch to separate helpers | C07. |
| 238 / 280 / 2a0 | Component F-state and runtime controls perform conditional work. SetPowerPState only diagnoses | P16–P18. |
| 360 / 368 / 498 | ControlModeBehavior and UpdateMonitorLinkInfo use display +160/+168 from version 2100h. AdjustedColorimetry2 uses +198 from 2500h. Negative dispatch results can become success | Active display versus disabled, type, version gate, update and rollback. |
| 410 / 418 | Protected-session create/destroy wrappers validate adapter and arguments, log and return success or C000000D | Verify actual support and caller fallback separately from these diagnostic paths. |
| 420 / 428 / 430 / 438 / 440 / 448 | Log, bands, focus, context properties, suspend and resume | S07–S12. |
| 450 / 458 / 460 | VM data through `1418b4420` with operational gate. Exclusive access begins and ends through `1418aae90` and `1418acd20` under global `1413f3a85` | Resource ownership, rejection cases and balanced exclusive lifetime. |
| 478 / 490 / 5f8 | Resume, submit validation and priority change. The last passes signed fields through `1418a36b0` at `141882778` | S13, C03, S10. Preserve status and check effects on pending work. |
| 4a8 / 4b0 | SaveMemoryForHotUpdate checks service +1f8 and mode before `1419ad600`. Restore can acquire the service through `1418abd40` first, then `1419ad3e0` | Active and unsupported configurations, saved data ownership, replacement and failed restore. |
| 4d0 / 4d8 / 4e8 / 508 | From version 2900h flip log setup/update and target present ID use +318/+320/+328 with differing state gates. CancelFlips requires 3000h and uses +330 | Compare IDs, log advancement, cancellation terminal state, event order and status. |
| 4f0 / 4f8 / 500 | Backing store via `1418d54d0`, CPU event creation via `1418abbb0` with handle at +18, destruction via `1418ac290`. Invalid cases can yield C0000002 | Allocation lifetime, event signaling, ownership, release and rollback. |
| 560 / 568 | Memory basis via `1419ad590` for selected input kind. Destroy clears +18 and +10 | Track backing, reference lifetime and invalid arguments through migration. |
| 570 / 578 / 580 | Dirty tracking transitions to state 2, then 3 on successful setup. Stop conditionally calls `140e34b30`. Query requires expected state and merges a returned bitmap | Check absent backing, empty and dirty pages, reset, repeated query and stop, and feature claims on types 39/40. |
| 588 / 5a0 | Prepare checks eligibility, activates state and clears the working bitmap. End merges +3a8 into +1a8 and clears active state | Verify before, during and after, including interruption. |
| 590 / 598 / 5a8 / 5b0 | Immutable/mutable migration save and restore wrappers validate arguments and trace only | Determine who actually owns serialization. Keep these four out of the functional count. |
| 5b8 / 5c0 / 5c8 | Virtual interrupt uses +1f8 then `1419ad9c0`. Resource and pause wrappers only validate and trace | Guest capability, interrupt routing and which layer owns actual pause. |
| 5f0 | CollectDbgInfo2 calls `1418a3290`, preserves C0000017 and maps other negative outcomes to C0000001 | Collect the same synthetic diagnostic case through all three diagnostic DDIs. |


### Escape inventory

[A/D] Starting at `140e9dd38`, walk the twelve families and each 0x38-byte descriptor sequence, excluding family headers and terminators. The **666 nonzero IDs** match the [Rust catalog](src/nvidia/src/rmapi/escape_table.rs) as a set. The family and flags columns match in that comparison. The dispatch algorithms differ.

- **E01 — selection.** `1418803b0 → 14188ffd0 → 1418a3580 → 1418b71b0 → 14192c110` includes optional concurrency accounting, readiness, caller form and context resolution. `14192d410` handles envelope version, declared and transport lengths, client and family selection, then per-row size policies. The [ordinary Rust dispatch](src/nvidia/src/rmapi/mod.rs#L1003) accepts a declared length within the transport and its catalog fallback uses a minimum size.
- **E02 — eligibility and execution.** `14192d700` checks applicability. Row +28 is a Boolean predicate. The separate family +08 handler is invoked at `14192c8cc` with a conditional second call at `14192c9f0`. For example, family 01 reaches `14192a7b0`. Counting predicates as implemented handlers would overstate coverage.
- **E03 — completion.** Stock reconstructs headers, conditionally clears payload, dispatches, cleans up and can return a per-request status at +2c independently of transport status. In the [fallback](src/nvidia/src/rmapi/mod.rs#L1190) a recognized, sufficiently sized request preserves the payload and is marked successful. The [GSP wrapper](src/nvidia/src/rmapi/mod.rs#L2080) forwards selected operations. Compare both statuses, bytes returned, changed fields, asynchronous completion and resulting objects. Check admin and WDDM callers separately. For example the [special WDDM 20801002 path](kernel-wddm/src/dxgk.rs#L6132) sets +2c to zero while the ordinary fallback writes one. Determine which convention applies to each route.
- **E04 — width.** Eight descriptor size fields exceed the Rust catalog's u16. All eight catalog entries read 65535. Preserve the original field width and mode in the offline comparison. Size semantics vary by descriptor. No live invocation is inferred.

| ID | Stock size field, decimal | Rust size field |
|---|---:|---:|
| 01000163 | 65,612 | 65,535 |
| 07000090 | 220,088 | 65,535 |
| 07000124 | 3,170,488 | 65,535 |
| 07000125 | 3,170,488 | 65,535 |
| 0700019e | 262,256 | 65,535 |
| 07000208 | 110,072 | 65,535 |
| 07000236 | 480,512 | 65,535 |
| 0700023c | 156,488 | 65,535 |

**E05 — explicit versus fallback.** Resolve aliases in [esc_id](src/common/abi/src/wddm.rs#L235), collect named and literal patterns of the outer match in dispatch_nvl_escape, then intersect with the catalog. There are **69 explicit IDs and 597 fallback IDs**. Two explicit IDs, 0100013f and 01000089, have empty arms. Three more, 01000021, 0100007c and 01000088, clear the payload. An explicit arm still needs verification. The fallback set is an audit queue, with 93 distinct predicate addresses across all families. Only a matching request on an identified route can establish a user-visible difference.

The family is the high byte. For example, family 01 and suffix 002 identify 01000002. Each listed ID is its own tracking key. Empty families had a header but no nonzero row.


| Family | Rows | Explicit | Fallback | Distinct predicates on fallback | Fallback IDs by low 24 bits (hex) |
|---|---:|---:|---:|---:|---|
| 01 | 317 | 48 | 269 | 42 | 002, 004, 006, 007, 008, 009, 00a, 00b, 00c, 00d, 00e, 010, 013, 016, 01b, 01c, 023, 024, 025, 026, 028, 029, 02a, 02c, 02d, 02e, 02f, 030, 031, 032, 036, 037, 038, 039, 03a, 03b, 03c, 03d, 03e, 03f, 040, 041, 042, 043, 045, 047, 048, 049, 04a, 04b, 04c, 04d, 04e, 050, 051, 052, 053, 054, 055, 056, 058, 059, 05a, 05b, 05d, 05e, 061, 063, 064, 067, 06c, 070, 071, 072, 073, 076, 078, 079, 07a, 07b, 07d, 07e, 07f, 081, 083, 084, 085, 086, 08a, 08c, 08d, 092, 093, 094, 095, 096, 099, 09a, 09d, 09f, 0a0, 0a1, 0a2, 0a3, 0a4, 0a5, 0a6, 0a8, 0a9, 0ab, 0ac, 0ad, 0ae, 0af, 0b0, 0b1, 0b2, 0b3, 0b4, 0b5, 0ba, 0bb, 0bd, 0be, 0bf, 0c0, 0c1, 0c2, 0c8, 0cb, 0cc, 0cd, 0cf, 0d1, 0d2, 0d3, 0d6, 0d7, 0d8, 0d9, 0da, 0db, 0dc, 0dd, 0de, 0e0, 0e1, 0e2, 0e3, 0e4, 0e5, 0e6, 0e7, 0e8, 0e9, 0ea, 0eb, 0ec, 0ee, 0ef, 0f0, 0f1, 0f2, 0f3, 0f4, 0f6, 0f7, 0f8, 0f9, 0fa, 0fb, 0fc, 0fd, 0fe, 0ff, 100, 101, 102, 103, 104, 105, 106, 109, 10a, 10b, 10c, 10d, 10f, 111, 112, 114, 115, 116, 117, 118, 11a, 11b, 11c, 11d, 11e, 120, 121, 123, 125, 126, 129, 12a, 12b, 12c, 12d, 12e, 12f, 130, 131, 132, 133, 135, 136, 137, 138, 139, 13a, 13b, 13c, 13d, 141, 142, 143, 148, 14b, 14c, 14f, 151, 153, 154, 155, 156, 157, 158, 159, 15a, 15b, 15d, 15f, 160, 161, 163, 167, 168, 169, 16a, 16e, 16f, 172, 173, 174, 175, 178, 179, 17a, 17c, 17d, 180, 181, 182, 183, 184, 185, 186 |
| 02 | 50 | 4 | 46 | 7 | 001, 003, 004, 005, 00f, 010, 012, 013, 015, 016, 01a, 01c, 01d, 020, 021, 022, 023, 024, 025, 027, 028, 02a, 02b, 02d, 02e, 02f, 030, 031, 032, 033, 035, 038, 039, 03a, 03b, 03d, 03e, 03f, 040, 041, 042, 043, 044, 045, 046, 047 |
| 03 | 0 | 0 | 0 | 0 | — |
| 04 | 0 | 0 | 0 | 0 | — |
| 05 | 26 | 17 | 9 | 1 | 001, 002, 008, 00a, 00d, 00f, 022, 023, 025 |
| 06 | 14 | 0 | 14 | 3 | 001, 002, 003, 007, 008, 009, 00c, 00d, 00e, 00f, 011, 012, 013, 014 |
| 07 | 245 | 0 | 245 | 40 | 002, 003, 004, 005, 006, 007, 008, 009, 00d, 00e, 00f, 012, 013, 016, 017, 023, 027, 029, 02a, 02c, 02e, 02f, 033, 035, 03b, 03c, 050, 053, 057, 05a, 05b, 05c, 05d, 05e, 05f, 062, 06d, 087, 08e, 08f, 090, 09d, 09e, 0a4, 0a5, 0a9, 0aa, 0ad, 0ae, 0af, 0bd, 0be, 0c0, 0c1, 0dd, 0de, 0e1, 0f0, 0f1, 0f2, 0f3, 0f5, 0f6, 0f7, 0fc, 0fd, 0fe, 0ff, 101, 102, 103, 104, 105, 106, 107, 108, 109, 10a, 10c, 111, 112, 113, 114, 116, 117, 118, 119, 11a, 11b, 11c, 11e, 11f, 120, 121, 122, 123, 124, 125, 126, 127, 12a, 12b, 12c, 131, 136, 137, 138, 13a, 13b, 13d, 13e, 143, 144, 14b, 14d, 14e, 14f, 150, 151, 152, 153, 154, 158, 159, 15a, 15b, 15c, 15d, 160, 161, 162, 163, 165, 166, 167, 170, 171, 172, 173, 174, 176, 177, 178, 179, 17d, 17f, 180, 181, 189, 18a, 18b, 192, 193, 194, 199, 19a, 19c, 19d, 19e, 1a2, 1a3, 1a7, 1a8, 1a9, 1aa, 1ab, 1ac, 1ad, 1ae, 1af, 1b0, 1b1, 1b2, 1b3, 1b4, 1b5, 1b6, 1b7, 1b8, 1b9, 1bd, 1be, 1c0, 1c2, 1c8, 1ca, 1cb, 1ce, 1d3, 1d4, 1d9, 1db, 1e2, 1e3, 1e4, 1e6, 1e7, 1e8, 1e9, 1ea, 1eb, 1ec, 1ed, 1ee, 1f1, 1f2, 1f4, 1f5, 1fd, 1fe, 200, 203, 204, 207, 208, 209, 20a, 20c, 20d, 210, 211, 212, 213, 214, 215, 216, 217, 21b, 21d, 227, 22a, 22b, 22c, 22d, 22e, 22f, 230, 231, 232, 233, 235, 236, 237, 23c, 24b |
| 08 | 0 | 0 | 0 | 0 | — |
| 09 | 1 | 0 | 1 | 1 | 003 |
| 0b | 1 | 0 | 1 | 1 | 001 |
| 0c | 6 | 0 | 6 | 6 | 001, 002, 003, 004, 005, 006 |
| 0d | 6 | 0 | 6 | 3 | 001, 004, 005, 006, 007, 008 |

### Second pass through shared callbacks

This pass follows the [callback matrix](#callback-matrix) into the stock delegates. The earlier **review** label describes the shape of the Rust body. Use the slot as the stable key even if the function name changes. Source links in the matrix point to the corresponding Rust entry. The comparisons below use the same 621.01 image and build 2467. Guest REA established function boundaries. The argument, state and call comparisons are from the matching instructions and Rust. No new VM run is implied.

[Callback review index](#callback-review-index) · [Root page table size and writeback](#root-page-table-size-and-writeback) · [Device lifecycle](#device-lifecycle) · [Allocation and process ownership](#allocation-and-process-ownership) · [Display ownership and timing](#display-ownership-and-timing) · [Contexts, node metadata and timestamps](#contexts-node-metadata-and-timestamps) · [Root binding and CPU aperture accounting](#root-binding-and-cpu-aperture-accounting) · [Engine groups and recovery](#engine-groups-and-recovery) · [Progress and recovery callbacks](#progress-and-recovery-callbacks) · [Submission queue and preemption ordering](#submission-queue-and-preemption-ordering) · [Paging dispatch](#paging-dispatch) · [Adapter power selectors](#adapter-power-selectors) · [Private reply producers and vblank](#private-reply-producers-and-vblank) · [Second image coverage pass](#second-image-coverage-pass)

#### Callback review index

The [constant callback list](#constant-callbacks) covers 30 bodies. The other 71 Rust assignments marked **review** in the matrix are indexed once below by their primary comparison. Of these, 69 have a stock registration and two are port-only. This index locates evidence and tests. It does not mark any slot closed.

| Slot offsets | Comparison |
|---|---|
| 008 010 018 020 070 258 290 | [Device lifecycle](#device-lifecycle) |
| 038 0d8 240 248 250 3a0 | [Engine groups and recovery](#engine-groups-and-recovery) and [progress callbacks](#progress-and-recovery-callbacks) |
| 040 048 050 128 130 138 140 148 150 158 160 170 230 340 348 3e8 3f8 400 | [Display ownership and timing](#display-ownership-and-timing) |
| 058 060 | P06–P14 and [adapter power selectors](#adapter-power-selectors) |
| 088 | [403 ranges](#1-the-403-measured-ranges) and [adapter queries](#adapter-queries) |
| 090 098 0a0 0a8 0b0 190 198 2e8 2f0 300 308 | [Allocation and process ownership](#allocation-and-process-ownership) and [aperture accounting](#root-binding-and-cpu-aperture-accounting) |
| 0d0 2d0 | [Submission queue](#submission-queue-and-preemption-ordering) and C01–C03 |
| 0e0 | [Paging dispatch](#paging-dispatch) and C10–C11 |
| 100 108 120 480 | Y15, Y05 and Y08–Y09 in [synchronization](#4-synchronization-and-recovery) |
| 110 | [Escape inventory](#escape-inventory) |
| 180 2a8 4c8 | Y01–02 and [vblank](#private-reply-producers-and-vblank) |
| 1a8 1b0 380 388 390 488 | C04–C08 in [submission](#3-command-submission) |
| 1d0 1d8 298 2b8 2c0 | [Contexts, node metadata and timestamps](#contexts-node-metadata-and-timestamps) |
| 2d8 2e0 | [Root binding](#root-binding-and-cpu-aperture-accounting) and [sizing](#root-page-table-size-and-writeback) |
| 370 378 | S14, [scheduler](#2-scheduler-architecture), port-only |

#### Root page table size and writeback

**C09a · slot 2e0 [A/D]** — The guest WDK 10.0.28000.0 shared/d3dkmddi.h declares NumberOfPte as in/out and PhysicalAdapterIndex as input. Stock passes the original arguments to +30 at `141881425`. The selected memory service at adapter +6608 comes through +1f0 → `1400a4280`. At `14194b020` the constructor choice depends on bit 11 of the second capability QWORD, then the value 170h at adapter +45a8. The observed constructor tables `140e9fb48`, `140e9fa28` and `140e9f8c8` **all resolve +30 to `1419a03a0`**.

- The stock calculation at `1419a03bf–3db` performs a 32-bit left shift of the count by 3, rounds that byte count up to a 4 KiB boundary using 64-bit arithmetic, returns the size through the helper's size output and writes size divided by eight back to the count.
- [2467](kernel-wddm/src/dxgk.rs#L3672) uses the larger of 4096 and eight times the original count on x64, leaving the count untouched. Missing arguments also yield 4096. Stock initializes its separate size output to zero.
- There are two independent differences. Below 512 entries a nonzero input can give the same byte size with a different count. Beyond one page a partial final page can change both. A size-only test misses the first class.

**[E/V] Offline comparison** — executed only the straight-line stock arithmetic from `1419a03bf` up to but excluding `1419a03db` in Unicorn 2.1.4 with synthetic memory. Compiled the matching Rust DDI body and argument structure on x64 with logging replaced by an empty function. Used valid synthetic arguments, physical adapter zero, every integer input from 0 through 4096 and no GPU access. Checked the returned size, mutated count and unchanged adapter index. The size differed in **3,578**, count in **4,088** and either output in **4,089 of 4,097** cases. All eight equal pairs were positive multiples of 512. The synthetic sweep includes zero to distinguish arithmetic, without assuming the OS issues that input. These counts carry no workload frequency information.

| Input PTE count | Stock bytes | Stock output count | 2467 bytes | 2467 output count |
|---:|---:|---:|---:|---:|
| 0 | 0 | 0 | 4096 | 0 |
| 1 | 4096 | 512 | 4096 | 1 |
| 511 | 4096 | 512 | 4096 | 511 |
| 512 | 4096 | 512 | 4096 | 512 |
| 513 | 8192 | 1024 | 4104 | 513 |
| 1023 | 8192 | 1024 | 8184 | 1023 |
| 1024 | 8192 | 1024 | 8192 | 1024 |
| 1025 | 12288 | 1536 | 8200 | 1025 |
| 4096 | 32768 | 4096 | 32768 | 4096 |

**Next check** — capture actual input counts, both outputs, VidMm allocation sizes, SetRootPageTable entry counts and later binding success under the same mode. Check reuse, page-boundary changes and the private PDE separately. If Windows always asks for 512-aligned nonzero counts here, the arithmetic gap cannot explain a failure on those calls.

#### Device lifecycle

For this table the lifecycle bit is adapter byte +c2c mask 0x10. Stock tests it in both directions. Its value also gates deferred interrupt insertion (Y03). At `1418b5699` the start sequence sets it after `141874a80`. At `1418b5a4b–ac4` the stop sequence tests and clears it around conditional teardown. Verify which path owns it before changing polling or ISR behavior.

| Slot | Stock action [D] | Port difference and test |
|---|---|---|
| 008 | AddDevice validates PDO and output, invokes `1418a30f0` at `14197a295` and preserves status | [Port](kernel-wddm/src/dxgk.rs#L1798) allocates locally, publishes context, increments a live count and attempts admin creation. Compare publication, ownership, allocation failure and the effect of admin creation failure. Inner stock allocation remains open. |
| 010 | StartDevice requires all five pointers. Subtype other than 2 brackets work with `141901e70/141903080`. Already-started returns success without rewriting counts. Otherwise `14197d36a → 1418a3910` preserves status | [Port](kernel-wddm/src/dxgk.rs#L1845) accepts absent start or count inputs, runs initialization and supplies 1/1 when present. Exercise repeated start with sentinel counts, partial initialization, BAR and GSP ownership, poller creation and failure cleanup. |
| 018 | StopDevice tests the same bit at `14197d6ff`. Clear skips stop successfully. Set calls `1418a3950` and propagates status | [Port](kernel-wddm/src/dxgk.rs#L2232) runs teardown on nonnull context. Check duplicate stop, stop after failed start, interrupt drain and last callback before unmap. |
| 020 | RemoveDevice calls `1418a3780` at `14197cb0b` without the same start-bit gate | [Port](kernel-wddm/src/dxgk.rs#L2267) frees local execution, firmware and adapter resources, then releases last admin ownership. Compare remaining resources and propagated failure after normal, failed and surprise stop. |
| 070 | Unload calls `14197e2a0`, performs conditional destructors, a residual object list walk at `14197da95–db36`, array cleanup, last-reference action and global cleanup | [Port](kernel-wddm/src/dxgk.rs#L2655) records, flushes and destroys the admin device. Prove any equivalent work moved to earlier callbacks, including the partial-start case. |
| 258 | StopDeviceAndReleasePostDisplayOwnership checks type and support. Disabled can return C00000BB. Enabled reaches target-specific +1d8 → +90 at `14188631a`, passing target and display data and preserving status | [Port](kernel-wddm/src/dxgk.rs#L6456) ignores target, clears 0x28 bytes when present and calls ordinary StopDevice. Check selected target, returned format, geometry and ordering relative to stop. |
| 290 | NotifySurpriseRemoval selects type 1/4, subtype 1, calls `1418af250` with removal type. Invalid context and negative dispatch results can become success | [Port](kernel-wddm/src/dxgk.rs#L6492) clears active context and ignores removal type. Compare removal variants, late work and the disposition of queued requests. |

#### Allocation and process ownership

The common stock readiness condition below is +f0c clear and +476c set. Different callbacks deliberately produce different statuses and different output mutations when it fails. Reproduce those branches with synthetic lifecycle states. In particular, clearing the first output is observable even when the returned status has already diverged.

| Slot | Stock behavior [D] | Port difference and test |
|---|---|---|
| 090 | CreateDevice has an exception to the +f0c test for an atomic observation of 1 at +f10. A failed gate clears args+0. Negative delegate results and missing inputs yield C0000017 at `14187d8b9 and 14187da86` | [Port](kernel-wddm/src/dxgk.rs#L3220) validates process and creates a device wrapper. Compare ready, transitional and unavailable states, handle publication and allocation failure. |
| 098 | CreateAllocation rejection clears args+18 and returns C0000017. `14187d033 → 1418a3390` preserves C000000D, C0000017 and C01E0009. Other negatives become C000000D | [Port](kernel-wddm/src/dxgk.rs#L3283) performs per-item creation and batch rollback, synthesizes a resource handle on one path. Compare no-write versus clear, first/middle/last failure and lifetime after retry. |
| 0a0 | DestroyAllocation forwards the whole request at `14187e7b9`. Null or negative outcome can return success | [Port](kernel-wddm/src/dxgk.rs#L3471) rejects nulls and releases individual records. Check resource flags, shared last reference and teardown of all allocations in a resource. |
| 0a8 | DescribeAllocation at `14187e553` delegates and can mask failure. Its exit reads dimensions, format and +1c/+20 | [Port](kernel-wddm/src/dxgk.rs#L3493) supplies wrapper values, with 1×1 and format 21 defaults. Compare every written field using sentinel-filled outputs. The stock exit reads alone do not prove writes. |
| 0b0 | Standard data at `141881b4c` calls `1418a35e0`. Negative and null results become C0000017 | [Port](kernel-wddm/src/dxgk.rs#L4686) builds 0x24a bytes locally with zero resource size, rejects type 6 and can return BUFFER_TOO_SMALL. Test both size query and fill on each supported type. |
| 190 | DestroyDevice queries owner via +50 and invokes `1418a34c0`. Missing object and failed delegate can return success | [Port](kernel-wddm/src/dxgk.rs#L3269) ignores core result and frees the wrapper. Check release order of child contexts, allocations and device-specific opens. |
| 198 / 1a0 | OpenAllocation uses device +50, reads the first item, clears its +18 on failed readiness and otherwise calls device +18 at `141882c78`. It uses the same error filter as 098. Close calls device +20 at `14187b326` | [Open](kernel-wddm/src/dxgk.rs#L3523) derives a tagged handle from the allocation and rewrites a private size. [Close](kernel-wddm/src/dxgk.rs#L6444) returns success. Compare the same allocation opened twice on different devices, partial close, reopen and final release. |
| 2e8 / 2f0 | Map and unmap pass full requests to +1f0 then +18/+20. Disabled succeeds, missing service can return C0000225. A negative delegate result can be suppressed after `140df6250` | [Port](kernel-wddm/src/dxgk.rs#L4437) reduces the page list to its first element. The [map record](src/nvidia/src/wddm_state.rs#L1673) keeps allocation and count too. Unmap uses the first element alone and discards errors. Compare later pages, segment, adapter and backing page identity. |
| 300 / 308 | CreateProcess clears args+8 on readiness failure and otherwise propagates `1418a3420`. Destroy checks a low-DWORD sentinel and can forward a zero handle to `1418a3520`, preserving the result | [Port](kernel-wddm/src/dxgk.rs#L3613) allocates an architecture-selected VA object and wrapper, rejects zero on destroy and ignores the core destroy result. Verify publication, failed creation, process/device reference order and teardown after migration. |

#### Display ownership and timing

**[D] Registration and dispatch** — the initializer at `1461e50e7` installs 160 and 168 if mask 1000h is clear at `1413bbca0`. At `1461e535b` and `1461e53d4` a nonzero byte at `1413f4369` allows 3b8 and 3e0/3e8 respectively. A word store of 0101h at `1461e5a31` includes this byte. Verify final registration and invocation. Stock adapter table `140e98a20` leads through +1d8 to the [display owner](#private-reply-producers-and-vblank). Service offsets below are relative to its table `140e98dd0`.

**Shared decisions** — child queries check adapter +10 in {1, 4} and +14 == 1. Some wrappers can substitute another adapter when globally enabled, count exceeds one, the candidate differs and its +1c8 equals one. Many display operations require +f0c clear and +476c set, otherwise they succeed without dispatch. Slots 128, 130, 138, 148, 158 and 160 can return C0000017 on null or validated type 4 and map unexpected negative results to that code. Test the no-write paths with prefilled outputs. Repeat with display enabled and disabled.

| Slot | Stock decision or effect | Difference in 2467 and comparison |
|---|---|---|
| 040 | `14197be1d → 141953de0` requires (count + 1) × 0x1c bytes and calls +2d0. | [Port](kernel-wddm/src/dxgk.rs#L2302) requires 0x38, clears the buffer and supplies one DP child UID 100h plus sentinel. Compare actual count, descriptor ordering, terminator and trailing bytes. |
| 048 / 050 | `14197c15c` can zero args+8 and succeed without querying. Otherwise `141953ed0` forwards the nondestructive flag via +2e0. `141953f80` forwards UID via +2d8 and preserves C01D0008. | [Status](kernel-wddm/src/dxgk.rs#L2336) searches connected heads by UID without the type or flag decision. [Descriptor](kernel-wddm/src/dxgk.rs#L2356) reads local EDID without UID selection. Exercise unknown UID, end of data and connection changes. |
| 128 / 130 / 138 | Support +c0 at `141881f60` can leave the support byte untouched on bypass. `1418850c7` can return C01E0323 before functional recommendation +d8. Cofunctional enumeration calls +b8 at `14187ffaa`. | Port forces support and performs neither recommendation nor enumeration. Check topology rejection, pinned modes and callback enumeration order. |
| 140 | `140de19a2` supplies a helper Boolean to +130. Negative status can become success. With +476c clear, +bc8 == 2 and nonzero +bd5, +138 can run with result discarded. | [Port](kernel-wddm/src/dxgk.rs#L2425) flips one primary and translates errors. Check disabled paths, previous address and notification order. |
| 148 | Count-two special case at `14188b3d9` can skip work when +ee8 matches a global. Otherwise may substitute adapter then invoke +c8. | [Port](kernel-wddm/src/dxgk.rs#L2463) sets visibility under its state lock. Compare source fan-out, multiple adapters and duplicate calls. |
| 158 / 160 | Active path +e0 at `14188c7fa` preserves C01E0346. Monitor recommendation +d0 at `1418857da` omits adapter substitution. | Port checks pointers and succeeds. Compare path changes and returned monitor modes, including no eligible mode. |
| 170 | Early helper at `141881667` can zero just one field. +a8 → `1400a42b0 → 1416690f0` can remap target, use an alternate query or 5070020c, double timing values, rescale active lines and classify out-of-range as blank. Inner C00000E5 may be masked. | [Port](kernel-wddm/src/dxgk.rs#L2502) reads both fields and propagates errors. Test transitions into and out of blank, interleaved heads and stale field preservation. |
| 230 | `141884e64 → 141955c20` writes capability value 7 at +10 within a guarded sequence. | [Port](kernel-wddm/src/dxgk.rs#L6448) returns success without filling that field. Compare prefilled output and status. |
| 340 / 348 | Version at least 2100h. Support +128 and address +140. Address preserves C000022D. Disabled fallback +148 at `140de20b6` also checks plane count, first flag and nested value. | Port writes zero support at +20 and flips segment 2 at address zero using plane count. Compare enabled and disabled outcomes, per-plane addresses and retry behavior. |
| 3e8 | Version at least 2200h. +70 then `140e0c760`, bypass may preserve input and negative results may become success. | Port zeros 24 bytes. Compare queued and absent connection events. |
| 3f8 / 400 | Version at least 2200h. +118/+120 at `14188094d / 14188100d` with negative-result masking. | Port sets one plane, no features and unity scaling. Check per-source caps and ratios against actual support and presentation. |

**150 / 3b8 · timing transaction** — `14187bcd0` has no successful CommitVidPn path. It returns C0000017 for the surviving type 4 case and C000000D otherwise. The [port](kernel-wddm/src/dxgk.rs#L2480) selects head zero and UHD 4K60. [commit_mode](src/nvidia/src/gpu/display/mod.rs#L137) records connected, active, visible, mode and commit count. Separately the [port timing callback](kernel-wddm/src/dxgk.rs#L6616) returns success. Stock SetTimingsFromVidPn reaches +170 at `14188adcd` on the eligible path.

1. `1416764ff–697c` allocates and clears workspaces of 0xa0, 0x140, 0x6c8 and 4 × count bytes. Allocation failure returns C0000017.
2. `141676b03–6c3d` acquires synchronization objects. Processing pending state through +1b8(3) can return success early.
3. `141676cf0–6d8f` collects IDs from 0x38-byte entries carrying flag 8, checking `14172c0c0` and `141563ec0`.
4. `14167722b–7396` saves the handle, matches IDs with 0x168-stride state, copies timings, calls `141675df0` and conditionally `14171f450`.
5. `1416773b0–7541` updates masks and mixed-entry flags, calls `141677ac0`, refreshes fields and retains the worker status.

Compare active registration, callback order, input IDs, per-target timings, pending work, effective mode and returned status. The local 4K selection alone establishes no change to MTT's 1080p output, pacing or game performance.

**Stock-only flip logs [D]** — slot 4d0 via +318 → `1415ee390` maintains 0x50-byte records, checks 0x40, allocates 0x8b8 bytes, sets capacity 0x1f and synchronizes removal. Slot 4d8 via +320 → `140da9690` can reuse a cached index or walk a 64-entry ring backward, check the successor, sample calibration and append via `140da4420`. Slot 4e8 via +328 → `140da87f0` stores a threshold. Slot 508 via +330 → `140da5100` resolves mapped entries, writes the first result and calls `140da8830` when the threshold is reached. The port has no corresponding slots. Verify queue negotiation, threshold equality, wrap, cancellation, log removal and delivery across mappings.

#### Contexts, node metadata and timestamps

| Slot | Stock action [D] | Port and next check |
|---|---|---|
| 1d0 | `14187d385` resolves device +50. Requires +476c set and either +f0c clear or the old +f10 value equal to 1 in a compare-exchange of −1 to 0. Gate rejection clears the output handle. Device +28 handles eligible requests. Null arguments return C0000017. C01E0009 survives, other negatives become C0000017. | [Create](kernel-wddm/src/dxgk.rs#L4867) returns invalid parameter on null, allocates a wrapper and binds locally with rollback. Check handle clearing, +f10 side effects on rejection, private sizes, mapped errors and allocation failure. Inner +28 remains open. |
| 1d8 | `14187e97c–e9ac` checks context +78, invokes owner +50 and checks the owner again. +476c is diagnostic here. Missing owner or negative owner +30 outcome can yield success. | [Destroy](kernel-wddm/src/dxgk.rs#L4988) rejects null, tears down channel/root and paging state, destroys local state and frees the wrapper. Check last-owner behavior, positive delegated statuses and ordering with in-flight work. |
| 298 | `141880c40` requires both pointers and forwards the packed argument. **The next routine masks the index** at `1418a35c7` by zero-extending the low word, then dispatches on +ed8 to `1419440e0`. | [Port](kernel-wddm/src/dxgk.rs#L6502) also takes the low word. This matches. The port ignores the adapter pointer and uses a fixed list. Check null adapter, runtime node count and additional modes. |
| 2b8 | `140df52f0` → adapter +168 → `140e467b0`. Global rejection can return C000000D. +6628 lookup is bounded by +ef4. An ordinal at most the +270 result and nonzero +cb58 allow fresh sampling via `140df77f0(…,1)`, 1 GHz and CPU counter, caching +c6a8/+c6b0. Alternate path pairs fresh CPU time with cached GPU data. | [Port](kernel-wddm/src/dxgk.rs#L6674) ignores ordinals, reads timer high then low and QPC, and clears +18. Stock worker has no observed +18 write. Compare stale versus fresh pairs, flags, initialization, rollover and failure. Outer stock callback remaps unexpected negatives to C0000002. |
| 2c0 | `140df5370` resolves context +78 then +48. `140e46975–9cc` takes precision via +278(context +80) → +150. Zero returns C0000002. | [DDI](kernel-wddm/src/dxgk.rs#L6753) does not resolve the owner. [Formatter](src/nvidia/src/wddm_state.rs#L791) assumes 64 bits. Test unavailable precision, multiple engines and an output carrying previous values. |
| 2c0 continuation | `140e469d9–a99` shares the private skip, additional skip capped at 16 and paired selector. Paired mode extracts odd QWORDs and advances by twice the precision-derived width without an observed NumTimestamps write. `140e46a9a–b41` copies by remaining byte capacity and reports whole timestamps. | Port always writes count on success, copies only whole records, rejects misaligned offsets and undersized outputs. Test both modes, nonmultiple capacity, exact end, sentinel count and second call at the returned offset. Retain safe bounds on both input and output. |

**S02 · metadata translation** — `1419440ec` bounds by runtime count at +10, then reads type at +18 with stride 0x170. The 60 bytes at `141944264` index the eight RVAs at `141944244`. Types below are hexadecimal. The five [port records](src/nvidia/src/rmapi/mod.rs#L1846) use decimal IDs 1, 11, 12, 23, 24. Their kinds 1, 6, 6, 0, 0 agree with the stock dispatch for those IDs. Runtime order, names and supplemental fields still need a paired comparison.

| Descriptor type | Kind and extra work |
|---|---|
| 00 / 01 / 02 | 4 / 1 / 7 respectively |
| 0b–10, 1d | 6 |
| 13–15, 19, 36 | 3 |
| 1a, 1f, 20, 22, 23, 2c–2e | 2 |
| 0a, 16–18, 1c, 1e, 21, 24–2b, 35, 37–3b | 0 with `1419444d0` |
| All others | 0 with fallback text and diagnostics, then success for an in-range ordinal |

At `141944136–14e` kinds 1 and 6 can get a WORD at output +46 via `140e28200`. At `141944205–22b` +48 takes record +1e bit 0. Mask 02080000h on record +1c controls output +44 bit 0 while preserving other bits. The port clears 0x4a bytes and always sets +48 to one. Compare these outputs independently of kind and name.

#### Root binding and CPU aperture accounting

**[D] Slots 2d8, 2e8, 2f0 and 2e0** — adapter +1f0 → `1400a4280` returns +6608. At `1418a9661–96df` a zero +f0c selects creation. Otherwise the existing service gets +08 initialization. In the [root sizing](#root-page-table-size-and-writeback) factory, below 160h fails if the capability override is absent. All three concrete tables agree for **all four methods**. Which service a given boot actually uses remains to be recorded.

**C09b · SetRootPageTable** — `1419a21b0` rejects null arguments, takes state through context +78 then +a8, enters a guard and forwards segment, offset and count. At `1419a1703` a byte at +8380 + index × 8050h can make a repeat bind succeed immediately. The worker adds the offset to the segment base and computes inclusive indices using a 29-bit shift of +1a0 and +1a8.

| Path | Stock action | Difference to check in [2467](kernel-wddm/src/dxgk.rs#L4357) |
|---|---|---|
| `1419a175c–18e3` | Adapter +3b6c mask 8 set and second capability QWORD bit 3 clear select 00801816 with 0x28 bytes. Missing auxiliary object can succeed early. Command failure returns C000000D. Success sets the byte. | Port requires segment zero, sufficient entries, nonzero offset and context, supported node and hardware readiness. Compare early success, a changed root at the same index, repeated bind and resulting channel state. |
| `1419a18e8–1d89` | Query 90f10102 with 0x2c8 bytes, select descriptor pairs 1/2 or 2/3 via second capability QWORD bit 11, obtain three temporary mappings, cache metadata and mark bound. Copy eight-byte entries inclusively, generate directory entries via +e8/+d0. +3b58 influences count and second capability QWORD bit 14 selects another bank. | Port installs a private PDE and ensures a channel. Compare per-index ownership, bank selection, directory bounds, writes outside the private slot and visibility to other contexts. |
| `1419a1f66–2176` | 20802502 has no observed result check, then 90f10106 with 0xb8 bytes. Final failure returns C000000D. Mappings are released. No reversal of the earlier byte was visible here. | Port withdraws root readiness on setup failure. Check the outer context handler in C09 as well as the byte before deciding whether either implementation permits a retry. |

**[A34](#a34) · B401** — the differing byte at output +cdda is bits 16–23 of the little-endian QWORD at +cdd8. Stock copies adapter +d010 there at `1419563cd–3d4`. The explicit displacement references include initialization at `1418a3cf9` and the following accounting operations. This identifies a concrete producer. A single captured byte cannot identify which mapping or allocation produced the sample.

| Operation | Stock action [D] | Corresponding port behavior |
|---|---|---|
| Map · +18 → `141997000` | Requires service +19d0[index], uses a guard and groups only runs contiguous in **both** page arrays at `141997461–49e`. Segment flag 800h selects 64 KiB versus 4 KiB addressing. Allocation state also affects granularity. 00801802 uses 0x68 bytes and flags 10003h or 40010003h. Each successful run adds programmed bytes at `1419976a1`. A later failure stops without visible reversal. | [DDI](kernel-wddm/src/dxgk.rs#L4437) and [state](src/nvidia/src/wddm_state.rs#L1673) retain allocation, first aperture page and count. The other page identities, programmed runs and incremental byte accounting are absent from this path. |
| Unmap · +20 → `14199c8e0` | Same enable gate. Groups contiguous aperture pages alone, uses 64 KiB units, 10041h and zero backing data. Subtracts count × 65536 at `14199cd03–12` after complete success only. Clamps underflow to zero at `14199cdb4`. Command failure can leave the total unchanged. | Port removes by first page and suppresses lookup failure. Compare duplicate starting pages, holes, incorrect segment, partial unmap and repeated unmap, including the outer status filter. |

**Test** — query the whole +cdd8 field immediately before mapping, between runs and after unmapping in the same session. Hold the aperture run fixed and change only backing contiguity, then reverse the experiment. Preserve the other two A34 fields as controls. Include carry across byte +cdda, middle-run failure and both page sizes. Do not hardcode the observed B401 byte.

#### Engine groups and recovery

**[D] Y04, Y11–14 and S13** — adapter +378 → `1400a4300` returns +6600. `141939944` tests +c2d bit 0. The path through `141939a1b → 141964500 → 1419a81e0` constructs a 0xe3d8-byte service with table `140e9fcb0` and an adapter reference at +6ec0. On +a8 initialization failure stock calls +b0, destroys and clears the service, retaining C000009A. Also check +b0 → `1419a9ea0` at shutdown around `1418b5cdb–d14`. Capture this instance and the actual feature gates before attributing any of these branches to a boot.

**Y12 · +30 → `1419a9830`** — stock obtains a descriptor via adapter +278. The indexed byte table at `1419a9b14` covers 60 types, followed logically by dispatch via four RVAs at `1419a9b04`. The two membership masks agree exactly with the first two sets of indices in that table. Input types below are hexadecimal. Output at `1419a9ad9` is a mask of **node ordinals**. The [port](kernel-wddm/src/dxgk.rs#L2579) always chooses the requested node alone.

| Descriptor types | Target | Group |
|---|---|---|
| 00, 01, 16–18, 24 | `1419a9923` | Enumerate nodes via +270/+278, include members of type mask 0x1001c00003 |
| 02, 0a, 13–15, 1a, 1e–23, 25–2e, 35–3b | `1419a99bd` | Same enumeration with type mask 0x0fe07fefc4380404 |
| 0b–10, 19, 1d | `1419a9a5d` | Requested ordinal alone |
| Other values, including unsigned values above 3b | `1419a9a6a` | Diagnostic and count-derived mask of all nodes |

**Y12 · +38 → `1419a9b50`** — stock resolves a cached setting and can short-circuit to responsive when adapter +3b6c mask 8 is set, setting equals one and the mapped type is 13h–15h or 36h. Otherwise `14196e830` receives timing data and both ordinals. True clears Responsive, false sets it, retaining unrelated bits. The port writes the whole word as one. Test an unrelated bit pattern and a stalled sibling outside the shortcut. Establish the actual descriptor list before translating type groups to GB202 queues.

| Key and delegate | Stock actions [D] | Port difference and paired check |
|---|---|---|
| Y04 · +18 → `140e255a0` | `140e255c7–257ad` scans eligible node/engine pairs, compares cached progress, dispatches `140e2e7c0` and uses `140e40b20` for outstanding work. | [DPC](kernel-wddm/src/dxgk.rs#L6317) samples queue use and records completion, with semaphore work also in the poller. Check two engines advancing in opposite orders and the callback that reports each. |
| Y11 · +28 → `140e2d5c0` | `140e2d6a5–da3b` inspects rings, captures generation, conditionally synchronizes `140e2e010`, invokes capability-dependent operations, updates indexed progress and marks records. | [Port](kernel-wddm/src/dxgk.rs#L5903) retains one pending request per node and can notify immediately. Record requested, interrupted and resumed work per engine across overlapping requests. |
| Y13 · +40 → `140e55ed0` | Special state at `140e55f51–f82` returns C00002B6, auxiliary output and cached +26dc fence. Normal path increments +400c generation, validates via `141964300`, enters recovery via `140e36b80` and increments adapter +f1c indexed by 8 × node + engine. | [Port](kernel-wddm/src/dxgk.rs#L2601) traverses channels without engine isolation, writes submitted values to semaphores and advances notification and preemption maxima. Compare returned status and last aborted ID to work actually stopped on one engine. |
| Y13 · synchronized operation | `140e56142–562ba` prepares 32 entries. Capability bit 0x2d selects `140e37340` or `140e36d00` via `140df5550`. Dispatch status and callback outcome are separate. `140e56427–56528` updates affected objects at +360/+4a and conditionally calls `140e55700`. | A successful software update cannot establish either result. Test failed dispatch and failed operation separately, tracking every affected context and untouched sibling. |
| Y13 · fence reconciliation | `140e56620–569b5` processes returned IDs in rings with bases +8, capacities +7d8, stride 0x1e8. Releases flagged resources, calls `140e36a80` with fence minus one, transfers bit 0x10000 between records, updates progress, processes matching objects, exits recovery and reconciles cached aborted ID on success. | Port uses maximum submitted fence and clears pending preemption. Compare completed, pending, retired and aborted IDs independently, including ring wrap, a nonterminal aborted fence and delayed notifications. |
| Y14 · +48 → `140e569e0` | Resolves +e3c8 or indexed +dc08, checks callbacks, invokes object +38/+50 and atomically sets +114. `140e56e70–573d3` processes affected objects with fallback enumeration, conditionally invokes interface +148 and object +40, clears +6a8. | [ResetHwEngine](kernel-wddm/src/dxgk.rs#L6604) calls generic timeout reset and discards its status. Verify engine-specific stop, selected objects and resources retained for resume. |
| S13 · +50 → `1419aa210` | `1419aa33f–aa47b` clears +114, uses `140e17d90`, clears +6a8, consumes +6b0 and auxiliary +28, conditionally dispatches `140e5a0c0` through `140df5550`. | No port slot 478. Compare negotiated callbacks, reset without resume, first post-resume dispatch and completion. Hardware effects of the inner callbacks remain open. |

#### Progress and recovery callbacks

**Y12 [D/E/V]** — on the normal engine-status path, `14196e830` uses 8 × node + engine to compare submitted +f9c and processed +137c. No outstanding work or a missing pointer among the first four QWORDs of the next 0x1e8-byte record returns false. Otherwise it measures elapsed milliseconds from the later of record +1b0 and indexed service +4bc0. At `14196e91f–92b` an unsigned 32-bit **greater than or equal** comparison returns true. At `1419a9ce9–9d37` true clears Responsive and false sets it. The caller's earlier shortcut still applies.

| Context +235 bit 4 | Capability bit 56 | Context +234 bit 5 | Threshold in ms |
|---|---|---|---:|
| Clear | Either | Either | 2,000 |
| Set | Clear | Either | 60,000 |
| Set | Set | Clear | 60,000 |
| Set | Set | Set | 4,294,967,295 |

**Offline check** — emulated the complete helper `14196e830–e948` with synthetic x64 state, lane zero, capacity eight, frequency 1000, both orders of timestamps 20 and 100, eight flag combinations and nine elapsed values (0, 1999, 2000, 2001, 59999, 60000, 60001, FFFFFFFEh, FFFFFFFFh). Used no work, one valid record or one of four missing pointers. All **864** outputs agreed with the predicate. **82** would clear Responsive at the caller. [2467](kernel-wddm/src/dxgk.rs#L2590) always writes one for a supplied query. The count includes extreme arithmetic boundaries and says nothing about observed stalls.

| Key | Inner operation [D] | Divergence and check |
|---|---|---|
| Y13 | `140e36d73` and `140e373c6` preflight outstanding records per node × 8 + engine. Missing +1b0 without flag 10h or a first-record condition can return false and store C00000BB at callback +30. The first record can also set +34. | Port has no matching preflight in [ResetEngine](kernel-wddm/src/dxgk.rs#L2601). Capture Boolean, stored status, outer return and which fences remain outstanding. |
| Y13 | `140e36d00` compares cursors, marks records with 8, checks +e8/+f0, collects IDs conditionally and can call +d0 for later records. At `140e37273` flags masked by 204h equal to 4 preserve the prior aborted fence. Otherwise the first outstanding record +30 supplies the fence and updates +26dc/+2abc. | Compare prior, first outstanding and maximum submitted IDs when they are all distinct. |
| Y13 | `140e37340` tests +26dc against +22fc, derives start from +60 and +1f1c and skips mismatched sequences at +2c. Selection uses +80/+70/+78, +e8/+f0 and flag 200h. `140e37aef–7b90` can preserve the old fence without advancing +137c. Both variants synchronize +1b3c, copy +384c to +3c2c and clear +3754/+bb8 on success. | Check old-generation records after wrap and a no-change return. Software maxima cannot distinguish these outcomes. |
| Y11 | `140e2e0c0–22ef` starts at the later of mapped progress and +137c using sequence differences. Each false +d8 advances the candidate past that record. Only the suffix gets mask 30008h, conditional +d0 and bit 4h. Output +1c identifies the start. Capability bit 45, descriptor bit 14, unchanged start, progress and +e0 gate +58 and a +137c to +175c snapshot. | A successful callback can skip the last operation. Compare a partially preemptible ring, selected start, mark bits and externally visible progress against the port's node-wide pending ID. |
| Y04 | `140e2e85b–2ea53` advances for deltas 1–31, skips zero and handles negative or at least 32 separately. Drained cursors, pending +3754, newer than +3c2c and equal to +384c gate `140e2e4c0`. `140e40b97–40e97` takes indexed atomic ownership, advances +1b3c by compare-exchange, validates record identity and can refresh the target up to three times at lag 16. | Compare actual retirement and notifications at 0, 1, 15, 16, 31 and 32. Queue occupancy alone does not identify the eligible completion. |
| Y14 / S13 | `140e574cf` can fail with C0000001. Unless context +360 bit 15 is set, `140e55700` can propagate failure. Later +148 and +40 calls retain saved status. `140e36c40` selects one or multiple targets. Resume callback `140e5a0c0` sends a 0x50-byte type 0xb request via `140e260e0` and returns true for nonnull input regardless of that result. | Compare selected objects, inner dispatch status and outer result against generic reset and the absent resume slot. The request's downstream hardware effect remains open. |

#### Submission queue and preemption ordering

**[D] C01–03, C16 and Y11** — there are two levels of state in the legacy worker. Per-engine tracking uses 0x1e8-byte records with their own sequence and capacity. The adapter can separately defer a submission **or a preemption** through a shared 496-entry ring of 0x70-byte records. A check on one ring cannot establish capacity or retirement in the other.

| Step | 621.01 observation | Comparison with 2467 |
|---|---|---|
| Virtual entry | `1418a39b0` tail-jumps to `140e3bd50`. Missing private data can return C00000BB. Contextless work needs flag 40h. `140e3bec9–bf5f` separately handles zero length, context types 0/1/9 and a short path testing private type below 6, context type other than 9, +6c and channel +360 bit 15. | Compare context resolution and bypasses before the [port queue decision](kernel-wddm/src/dxgk.rs#L5660). Match the selected channel, identity and first mutated field on each path. |
| Virtual conversion | `140e3c055–c3d6` checks used length and capacity, handles the versioned 4e564441 envelope, can reuse stamped state or convert via `140e3c6a0` with 0x590-byte normalization. Flag 80h affects reuse. `140e3c478–c554` builds legacy arguments, calls `140e39780` once and can write context +2b0 to payload +158 on success. | Compare reuse, normalized private state, ownership, writeback and failed conversion before diagnosing a difference in the final DMA span. |
| Legacy owner | `140e3983c–39c47` checks +f10, +f0c and +f0d. Contextless flag 40h uses explicit node/engine selection via +278. No channel can still succeed. Without 40h flag 1 can also succeed without work. Context +78/+80 and +38 supply owner, node and engine. Private +388 mask 4 permits replacement via `140e1cca0`. | Compare accepted versus dispatched counts and selected owner on both contextless and redirected work. |
| Select channel | `140e39d01–39ded` tests private +58c in 0–2. Nonzero needs adapter +2a0 approval or type 16h or can fail C00000E8. +588 separately gates `140e444e0`. For nonempty work +388 bit 8 takes precedence over bit 7 for +58 versus +478. Empty work has its own fallback. Submit flag 4 can increment owner +a68, change private bits and refresh +358. | Check all four bit combinations, owner changes, empty work and failure after selection. Preserve the original input as well as transformed state when comparing locally. |
| Tracking | `140e3a193–3a360` reserves by next sequence modulo per-lane capacity and updates context +318. Occupancy diagnostics alone do not prove a wait. `140e3a377–3aa43` retains the selected objects, fence, DMA span, private pointer and flags, conditionally invoking `140de9f30` and marking +1e0 with 800000h. | Port captures decoded GP spans and reserves its sequence after queue admission. Test resource pressure after tracking allocation, pointer lifetime, cancellation and teardown. |
| Route | `140e3aa4d–3aacc` selects immediate if adapter +1d0 equals 2. Otherwise defer on pending work, or with +ba8 present, +250 clear, either false +50 or true +78, and nonzero +40 on that object. Immediate calls engine service +20 with arguments and tracking record. | Port uses hardware, payload, outstanding channel state and backlog. Compare identical input with only the mode, backlog or provider state varied. |
| Admit | `140e3aad5–3abcf` rejects raw DWORD producer + 1 equal to consumer with C0000017. Storage uses producer modulo 496. Marker 1, 0x60 argument bytes and tracking pointer precede producer increment and event +122e8. | [Port](kernel-wddm/src/dxgk.rs#L5742) checks wrapping distance below 256 and can return C000009A. The raw stock equality is distinct from a modulo-496 full check. Other bounds and actual occupancy need separate proof. |
| Failure | `140e3abf1–3ac24` marks +1e0 with 18h, clears private pointer +f8, calls `140e54080` and propagates a negative result. | Compare immediate failure, enqueue failure, accepted work followed by consumer failure and exactly-once reference release separately. |

**Preemption joins the same queue** — `140e2d410` performs the raw equality check before updating the per-engine pending fence. Backlog forces enqueue. With an empty queue, +ba8 must be present, +50 false and +40 nonzero for enqueue. Direct requests invoke +28 at `140e2d5a1`. Deferred requests store marker 0 and 16 argument bytes then signal the same event. [2467 preemption](kernel-wddm/src/dxgk.rs#L5903) records a pending ID and engine per node separately from its submission FIFO. Check submit A, preempt A, submit B, then reverse engine order while holding node fixed.

**Event worker [D]** — `141933390` builds a wait set of 9 objects or 16 with +ba8. `1419325d9` waits with stop +d470 taking precedence. `1419329ee–2a4f` checks and clears +122e8 and +1fc08 independently. The latter is serviced first via `140df5550`, even if its failure is only diagnosed. The submission flag leads to `141932e6b → 140e39310`. Rebuild at `1419330c7` replaces two arrays. Failure can exit through cleanup at `14193330e`. Compare a simultaneous wake, stop, reconfiguration and allocation failure with the [poller's](kernel-wddm/src/dxgk.rs#L4063) repeated attempts.

**Consumer [D/E/V]** — stock resolves +378 once and retains the head if no service is available. With a service, +476c clear or +f0c set skips dispatch **and consumes the entry**. Otherwise marker 1 calls +20 with the tracking record, 0 calls +28, and other markers skip dispatch. `140e393cd` increments the DWORD head without testing either result. The port retains the head on failed GSP lock acquisition. These gates have different meanings. Verify which, if any, can occur for the same work and which owner resolves an accepted but undispatched item.

Emulated `140e39310–3f2` with synthetic memory and intercepted only service lookup and the two dispatch calls. The 288 cases combine heads 0, 495 and FFFFFFFEh, both values of service availability and each adapter gate, stub results zero and C000000D, and six sequences (empty, 1, 0, 101, 010, 120). All head positions, dispatch order, argument addresses and tracking arguments matched the above rules across **60 stubbed dispatches**, including both ring and 32-bit counter wrap. This tests the consumer independently from actual scheduling and completion.

**Submit service [D]** — the immediate and queued paths both reach `140e3ac90` at engine +20. A failed conditional context +160 check or absent record +18 can mark +1e0 with 10h, clear +f8 and return C00000E8. `140e3aeee–3af3c` uses the packet lane and an additional modulus based on service +7d0 × f8h. `140e3af85–3b103` can divert on a context limit or +360 mask 8010h, clear +18, atomically set +1dc and call `140e54080`. That helper handles sequence minus one and moves 10000h to the previous record. Ordinary dispatch at `140e3b221` calls `140e576b0`. Negative status can become C000000D with flag 18h, private pointer clear, skipped `140e30a90` and common release. Disabled fallback has separate error reporting. Trace the same inner error through both entry paths to distinguish direct propagation, delayed disposition and record retirement.

#### Paging dispatch

**C10 / Y08 [D]** — the two calls in BuildPagingBuffer have different purposes. At `14187a8eb` the wrapper calls `140e26cd0` to extract operation-dependent fields. At `14187aa3d–a50` it resolves adapter +1f0, passes the returned memory service and the original request directly to `14194ac50`. The monitored-fence path also invokes that worker at `14190dd81`. A change to the shared worker can affect both interfaces.

The worker can return success early if adapter +f0c is set or request +128 is absent. It synchronizes on service +20. A positive value at +18 yields C01E0001. The DWORD at request +1c indexes 18 RVAs at `14194afd4`. All three [memory service tables](#root-page-table-size-and-writeback) have the same targets for slots +38 through +90. Check the inner result, final wrapper status, DMA cursor, bytes consumed and continuation separately on each operation.

| Decimal operation | Stock slot and effect [D] | Build 2467 difference and paired check |
|---|---|---|
| 0, 1, 3, 4, 7 | `14194af6e` returns C000000D. Above 17 also diagnoses at `14194af43`. | [Decoder](src/nvidia/src/wddm_state.rs#L851) rejects these. Compare outer error mapping and bytes left unchanged before declaring equality. |
| 2 | +50 → `1419945f0`. Wrapper pointer check can skip work. Null allocation succeeds. Otherwise reason 8 via `14199d310`, conditional indexed bit clear, +540, state Fh, synchronization around +260 and capability-dependent list processing. | [Discard](kernel-wddm/src/dxgk.rs#L5375) is a hint with no corresponding allocation walk. Check last reference, skipped entries, reuse and next access. |
| 5 | +38 → `141994fd0`. Validates segment at args+38. Requires allocation and selected +1ec bits. Null DMA has a separate path. Initializes or checks 0x1190 private bytes, needs more than four DWORDs and positive reservation. Can emit 2001800Dh, 70000000h, record span, pad, advance cursor and update indexed sequence. | [Map and unmap](kernel-wddm/src/dxgk.rs#L5378) both flush synchronously. Compare null DMA, more than one run, page boundary, private bytes, cursor and remaining size with receiver +70 equal to one and unequal. These are distinct from CPU host aperture slots 2e8/2f0. |
| 6 | +40 → `141995750`. Validates segment then succeeds without visible flush or emission. | Compare the unconditional port flush and its ordering with the preceding map. |
| 8 | +58 → `14199eeb0` after handling and clearing pending service +70. Direction 0/1/2 selects decimal bookkeeping and emission pairs 2/4, 1/8, 16/16. Bounds against allocation +e0. Starts at args+20 × 4096, adds actual output of `14199a890` and writes progress in pages even on some failure paths. | [Transfer](kernel-wddm/src/dxgk.rs#L5349) uses the supplied addresses and total. [Encoder](src/nvidia/src/paging.rs#L116) rejects direction above two. Check direction-specific effects, partial submission, retry and bounded size. |
| 9 | +60 → `14199eb30`. Initial reason 4, suppression gates, 240000h allocation mask and private +40 threshold 7. `141999530` fills, then allocation +1e8 mask 4000h can select `141994ae0`. Progress can reach twice the bounded size. | [Fill](kernel-wddm/src/dxgk.rs#L5316) builds one command for the supplied total. Compare skipped work and a failed second stage with and without first-stage advancement. |
| 10 / 13 | +80 → `141996520` can succeed for zero +48, reject empty list or update first record +18/+20. +88 → `14199ce10` validates two pointer levels at +38. Both use `14199ce90`. | [InitContextResource and UpdateContextAllocation](kernel-wddm/src/dxgk.rs#L5382) respectively do nothing in the case body or flush. Check object ownership, prior values and empty-list handling. |
| 11 | +70 → `1419a32d0` selects `14199dc30` for level zero and `1419a29f0` otherwise, diagnosing levels above two. Each checks the update mode independently. | [UpdatePageTable](kernel-wddm/src/dxgk.rs#L5187) writes only with zero mode and both pointers present. Check other modes that fall through to success, repeated entries, sparse clears, boundaries and final visibility. |
| 12 | +78 → `141995cc0`. Disabled bypass, capability-specific `141995f20` or more than 40 DWORDs and positive reservation. Computes span order from +48 minus +40, calls `141996e70`, records and finalizes DMA. | [FlushTlb](kernel-wddm/src/dxgk.rs#L5312) issues a synchronous flush. Check range, order, reservation, batch splits, CPU visibility and acknowledgment. |
| 14 | `14194af3c` returns C00000BB. | Decoder rejects with invalid argument. Compare final NTSTATUS after wrapper filtering. |
| 15 | +68 → `1419977c0` receives a separate payload. Flag bit 0 and segment other than Fh select segment base plus offset. First stage `14199d760` then capability-dependent operations. A negative result can prevent a second progress increment. | [NotifyResidency](kernel-wddm/src/dxgk.rs#L5389) conditionally flushes. Compare allocation size, address, both stages, null allocation and failure. |
| 16 | +90 → `14199c2c0`. More than ten DWORDs and at least one reservation. Mode 4 with +28/+30 via `140e1ebd0`, then record and finalize. | [SignalMonitoredFence](kernel-wddm/src/dxgk.rs#L5405) passes a signal command through [build_page_dma](kernel-wddm/src/dxgk.rs#L5103). Compare to Y08–09 including space, cursor, padding, visibility and ordering. |
| 17 | Version at least 2900h → +48 → `140e500d0`. Null allocation succeeds. Gated type 3 operation uses +68, type 5 bookkeeping can allocate 0x10 + 8 × count, expand consecutive entries or copy QWORDs and save +68. Allocation failure can still succeed. | Absent from the port enum. Verify negotiated version first, then compare initialization, count, expansion, allocation failure and retained state. |

At `140e26f67–f9d` the earlier extractor's +38 belongs to the object at args+128, distinct from operation 5's service +38. It combines that result with the object's +80 in the upper DWORD or uses all ones when absent. Keep object identity alongside every virtual slot.

**C10a · independent level and update mode** — the [x64 request layout](kernel-wddm/src/dxgk.rs#L756) disambiguates two selectors. The first switch at `1419a32eb–331b` reads **page table level** at +28. Both selected functions separately inspect **update mode** at +78. Crossing the three levels with all three modes is essential. Testing only level zero or only CPU updates misses different branches.

| Dimension | 621.01 [D] | Port and verification |
|---|---|---|
| Width and sources | Level zero at `14199e104` uses eight bytes. `1419a2b4c–69` selects 16 or 256 for level one and eight otherwise. `1419a2cd8–2d9e` can consume both +48 and +80 source arrays at stride 16 via `1419a0a00`. Other levels use `1419a1440`. | [Port level one](kernel-wddm/src/dxgk.rs#L5250) passes None for one dual PDE component, using a single source and fixed width. Test both source arrays, including independent empty and populated halves. Establish active configuration before expecting 256-byte entries. |
| Page size and clear | `14199dca0–dcc9` selects 4 KiB or 64 KiB using flag bit 3. `14199dd2a–dd4a` uses a segment base plus page number shifted by 12. `14199e049–e082` can select specialized repeat operations 1 for invalid, 2 or 3 for valid plus zero according to page size. | Port classifies segment one separately, repeats the first source and writes individual invalid or sparse entries. Compare valid, zero, both and neither across segments, page sizes and repeat flag. Exact native clear encoding remains open. |
| Method | `14199dff1–e044 / 1419a2b69–2bbd` allow direct CPU address or gated scratch storage with a 0x4000-entry check. `14199e12d–e19b / 1419a2dcd–2e3c` use address plus displacement for method 1 or segment-relative resolution via `14199b600` for 2. Both can emit through `14199a330`. | Port uses volatile stores and a CPU fence only for method zero. Check actual method advertisement, selected path and memory effects before treating a successful return as a completed update. |
| Range and capacity | `14199dfb6–dfd7 / 1419a2ae3–2b0b` start at start + progress and end inclusively at start + count − 1. Repeat can reset source displacement alone. Emission paths check descriptors, reserve 0x200 DWORDs, clip work to capacity and can return C01E0001. `14199e611 / 1419a3009` publish progress. | Port starts at the supplied index, loops over the full count and skips entries outside fixed per-level bounds. Check nonzero initial progress, repeated entries, insufficient space, exact boundary, final partial range and the next request after a split. |
| Additional passes | `14199e847–ea94 / 1419a31da–3269` can advance beyond the original count. The first groups contiguous pages and selects `1419a4410` or `1419a5a00`. Both paths can call `14194a7c0`. | Capture every call with the same request identity and compare the final page table and first GPU reader. A CPU memory fence alone does not establish completion of another pass. |

**C10b · related effects in other operations [D]**

- **10 / 13** — `14199ce90` sets allocation +14c bit 0 before checking +20 mask 240000h. Bit 18 can route to `141998220`. A gated type 5 private record requires count below seven and availability above one, otherwise C01E0001. Neither corresponding Rust arm performs these steps.
- **8** — `14199a965–9a0 / 14199abb8–abda` budget cumulative +348 against adapter +3b60, clip, count actual output and signal insufficient space on truncation. A gated page-chunk path exists at `14199aa2c–ab43`. [Port](kernel-wddm/src/dxgk.rs#L5156) retries a command as a unit. Compare total bytes and the first address of the continuation.
- **9** — ordinary 32-bit remap, 0xfffff000 row split and tail launches broadly agree with [paging.rs](src/nvidia/src/paging.rs#L55). Additional stock paths include format-dependent conversion, multiple passes at `1419998ed–b8c / 141999bbd–a2c7` and gated zero-fill synchronization with paired emissions, two atomic increments and a type 7 record at `141999713–870`. Check format, pattern, private records and final contents independently.
- **Finalization** — `141995660` and the port both have two zero DWORDs of padding at a 4 KiB cursor boundary and publish usage and cursor. Stock also updates a per-index maximum from private +39c to +1870 at `141995700–716` and conditionally subtracts consumed bytes from args+8 when context +70 equals one at `14199571d–733`. Verify both counters across more than one command sharing the same private state.

#### Adapter power selectors

**P07–09 [D]** — at startup `1418b4e62 → 1418c35a0` queries adapter +100 → `1400a4290 → 1400e5670`. Object lookup `14010c860` supplies the byte at +a8a. A failed lookup leaves the selector fields untouched. The successful paths yield these hexadecimal values. These are internal request codes. Their electrical and clock effects require downstream evidence.

| Object +a8a | Mask returned | State 1 +198c | 2 +1990 | 3 +1994 | 4 +1998 | 5 +199c | 6 +19a0 |
|---|---|---|---|---|---|---|---|
| Zero | 0103031b | 1 | 2 | 8 | 8 | 200 | 10 |
| Nonzero | 0103071d | 1 | 4 | 4 | 4 | 200 | 10 |

**[E/V] Selector check** — emulated x64 instructions from `1418c35f3` to just before `1418c36b3` in Unicorn 2.1.4. For each low-ten-bit mask 0 through 1023, seeded stack +30, zeroed EDI and filled the six destination words and state pair with A5 bytes. Verified all six outputs and the current/previous pair 1/0 on all **1,024** inputs. These are synthetic branch tests. Only two masks above came from the observed provider code.

- Any mask containing all bits of 1bh writes the first row. The independent 1dh test writes the second row, winning when both match. In both rows +199c is zero if bit 8 is clear, 200h when bits 8 and 9 are set and 8 otherwise.
- **928** retained the previous six words, **32** matched only 1bh, **32** only 1dh and **32** both. Each invocation started with fresh sentinels. This distinguishes preservation from zero initialization.

**Consumers [D]** — `14194c2d7` uses +198c on the ordinary return-to-D0 path via `141898510`. `14194c75a–7bb` selects +1990, +1994, +1998 and +199c for states 2–5, subject to the 400h override and alternate provider. State 6 reads +19a0 at `14194c971`. Track the adapter +1c0 operation separately from display notification, state publication and outer status. A false result can be logged with return zero. The invalid-state return is 57h. The port forwards a software state without this selection. Compare the actual object flag, requested action, lower operation, prior/current state and independent power and clock measurements across transitions.

**P01 / A01 / A02 / A14** — `14194c65a–673` requests three clock records at adapter +210e8 via `14194e550` and sets +21138 on zero status. A D0 path clears 0x60 bytes starting at +210e8 at `14194c614–623`. That interval includes the A14 cached QWORD at +21130 and the flag. Verify each field's producer and validity separately, including the first query after resume. Clearing the interval alone does not prove which fields the resolver fills.

#### Private reply producers and vblank

**[D]** — adapter table `140e98a20` at +1d8 invokes `140df7640`, returning the display owner at +5268. `1418adfc1–fea` allocates 0x29548 bytes, calls `141549f70` and installs `140e98dd0` before publishing the pointer. Allocation failure clears it and sets C0000017. This resolves the following ordinary display paths. A nonzero input at +add7 instead uses `1418ad880` and requires a separate object check. The [port private writer](src/nvidia/src/rmapi/mod.rs#L1458) lacks the matching per-source enumerations and expansion.

| Key | Producer in 621.01 | What to compare |
|---|---|---|
| [A13](#a13) | +2e8 → `14171ec70` clears 0x220 bytes. Provider +440 and version at least 2100h allow the +6e8 format query. Count at temporary +11c, FOURCCs at +120. P010 filtered below 2800h. Header 0101h and 0x44-byte source records depend on populated sources, `140dd5340`, +970 and scaling flags. | The private copy begins at temporary +c. Check formats, source eligibility, order and clearing on version boundaries. At `14171f0b3` bit 3 of +8a68 with version at least 2900h enables a synthetic first record, otherwise see reduced defaults at `14171f1b2`. Public ABI name unconfirmed. |
| [A22](#a22) | +990 → `1400a1b50 → 14159f870` clears 0xf80 bytes at +9e4b, sets +adcf from display +5344 == 1, consumes +add3 == 1 and delegates via `140d963c0`. Filters, groups and deduplicates eligible sources, up to 16 records of 0xf8 bytes. | Check +adcb count, geometry, identifiers, flags, 1000 × numerator / denominator or zero, and optional 0x78 extension via `14168a5c0`. Record area clears again on failure. Trace count separately on that edge. |
| [A21](#a21) | +d10 → `1400a0470 → 14158b0c0` resolves the copied key via `140da3050` or +fb0. Requires +f3a and nonzero +112c. Copies at most 0x200 bytes from +1178 to record +8. Writes index or FFFFFFFF at +4, original length at +208 and 1 at +20c. | Test failed lookup, no data, truncation and failure followed by success. Confirm length and index independently. Payload identity remains open. |
| A22 continuation | +d20 → `1400a2070 → 1415a25d0` at +addb runs even with zero expansion count. Enumerates +890/+898 with +3b0 and either validated +80 or +1121. Up to 16 records of 0x98 bytes, relative count +980. | Compare associated source, flags, identifiers and optional 0x78 payload. Test cases where this enumeration and +990 have different eligibility. |
| [A23](#a23) | `141936221–3f5` obtains information via adapter +a8 and owns a counted wide string at +4568/+456a/+4570. Cleanup at `14193817c` and `1419ab2be`. | Compare provenance, ownership, length, termination and release. Keep local strings out of traces. Exact text category remains open. |
| [A30](#a30) | +3f8 → `14000d230` reads display +292b8, also used as an enumeration bound. | Check against active enumeration and the later type 4/5 clear independently. |
| [A32](#a32) / [A35](#a35) | `1418a3e9d` initializes +1224a to zero. `1418b305b–3118` can set it on successful selector 5 returning exactly one. Requires +1d0 callback availability. Global 65e0h threshold separates newer helpers and the legacy path. | The [port](src/nvidia/src/rmapi/mod.rs#L1667) zeros two capability words. Separate selector result, capability bit, version and late overwrite. Feature meaning and negotiated value remain open. |

**Y01–02** — after the Boolean reversal and source differences already recorded, stock display +4a8 → `141571180` selects between two distinct implementations. The port changes software vsync and an interrupt mask. Check the actual branch and external effect separately from reported success.

- `14170e160` accepts type 3, otherwise C0000002. Source −3 calls aggregate +4b0/+4b8. Valid individual sources update +ab49[source] and invoke +4c0/+4c8 per mapped head. Failed +10c8 validation can succeed without changes.
- `14170dfd0` succeeds immediately if adapter +3275 is clear. For type 3 it handles four entries for −3 or one for an unsigned ID below four. +4d0(1) gates external calls on first enable and last disable. Test two sources on one head and one source on multiple heads, repeating enable and reversing disable order. Register effects remain open.

#### Second image coverage pass

**[A/D/V]** — continued from the 5,589 indexed candidates in [image coverage](#image-coverage). For the 3,193 distinct direct destinations outside unwind ranges, plus the four unindexed WDDM entries, scan executable bytes up to 96 bytes or the next indexed range. Stop at the first control transfer and accept an immediate tail jump only when it lands inside an indexed routine. This yielded 384 bridges including `1418803b0 → 14188ffd0` for Escape. Recompute direct closure after adding bridges and each set of targets. For the service tables use their method addresses or identified bridges. The last column counts indirect instruction sites inside the set. It does not count resolved edges.

| Cumulative additions | Newly included primaries | Total candidates | Outside | Indirect sites |
|---|---:|---:|---:|---:|
| Short bridges and Escape | 100 | 5,689 | 35,641 | 14,373 |
| Three memory services, +18/+20/+28/+30 | 7 | 5,696 | 35,634 | 14,394 |
| Engine +18/+28/+30/+38/+40/+48/+50/+b0 | 25 | 5,721 | 35,609 | 14,502 |
| 42 display table offsets | 259 | 5,980 | 35,350 | 15,397 |
| 906 materialized addresses | 2,040 | 8,020 | 33,310 | 20,035 |
| 77 further addresses | 189 | 8,209 | 33,121 | 20,426 |
| 9 further addresses | 45 | 8,254 | 33,076 | 20,496 |
| Independent data pointer census | 10,788 | 19,042 | 22,288 | 41,914 |
| 259 further addresses | 413 | 19,455 | 21,875 | 42,466 |
| 15 further addresses | 20 | 19,475 | 21,855 | 42,493 |
| 1 further address | 1 | 19,476 | 21,854 | 42,493 |

The display offsets are 70, 78, 90, a0–f8, 108, 118–150, 160–198, 2e8, 318–330, 3f8, 4a8, 990, d10 and d20, in hexadecimal at eight-byte intervals. Materialized addresses come from decoded seven-byte RIP-relative LEA instructions pointing to exact primary starts. Repeat from newly included routines until stable. The independent census reads aligned QWORDs in readable, non-executable sections. It found 5,989 distinct primary addresses, 5,750 outside the preceding set. A materialized address or data pointer may be unused, an alternate implementation or unrelated to this GPU. These weaker candidates require owner and dispatch evidence.

**Residual inventory** — subtracting the broad candidate set leaves 21,854 primaries. Section counts are 21,255 in .text, 262 PAGE, 172 PAGE_K, 70 PAGE_DD, 56 _KTEXT, 37 _DDTEXT and 2 PAGE_MCM. Among these, 5,339 have no incoming edge under the same direct and LEA rules within the remaining set. Of those, 3,734 reach only themselves within it. The union from all 5,339 covers exactly the 21,854 residual primaries. The largest starting points below overlap. Use them to find missing dispatch mechanisms before classifying individual implementations.

| Entry VA | Residual candidates including entry |
|---|---:|
| `140778200` | 1,853 |
| `140483e40` | 1,540 |
| `1417b0ab0` | 1,401 |
| `140792390` | 1,075 |
| `140144f30` | 902 |
| `1401781d0` | 900 |

The partition reconciles all 41,330 primary ranges for discovery only. It does not establish active execution, branch equivalence, coverage of unindexed code or that every functional difference is known.

**Table pointers to unindexed code [D/V]** — revisiting the same data sections found 4,086 distinct 16-byte-aligned executable addresses outside unwind ranges. Decoding at the pointed-to address identified **625** new residual targets reached by a simple tail jump. Of these, 159 jump directly and 466 first subtract eight from the second argument. The six largest groups above each have such a pointer. For example, the QWORD at `140f27c88` points to `1406a7560`, which adjusts the argument then jumps to `140778200`. Another at `140f24fd0` points to `1417a6560` and jumps directly to `1417b0ab0`. Check the adjusted object identity at the caller.

Adding just those two shapes to the preceding graph includes 14,856 more primaries, bringing the discovery set to **34,332**, with 61,851 indirect sites and **6,998** primaries still outside. The latter include 4,772 of the previous 5,339 starting points. Keep these table-derived candidates separate from the callback-proven entry paths.

**Longer bridges [D/V]** — applying the same 96-byte, first-transfer rule to the other table targets added 513 destinations and 896 primaries. Then considering unindexed executable addresses materialized by LEA in included routines added 21 destinations and 31 primaries. The cumulative discovery set is **35,259**, with 63,329 indirect sites and **6,071** remaining (4,248 of the original starting points). It still needs confirmation of dispatch, argument transformations and applicability for each owner.

**Conditional bridges and remaining RVAs [D/V]** — the straight-line rule misses wrappers that validate arguments before a tail jump. For example, StartDevice goes through `1418a3910` and jumps at `1418a3947` to `1418b47f0`. QueryInterface goes through `1418a3750` and jumps at `1418a376f` to `1419543e0`. This is a recurring reason to follow a wrapper past the first conditional branch.

Starting with pointers to unindexed executable code from data tables, direct calls/jumps and LEA sites in the included set, follow both sides of conditional branches. Stop a local scan at the next indexed range or 4 KiB, stop at a return or indirect transfer, and follow a direct target separately. Include exact primary addresses formed by LEA and resolve indexed branch destinations to their owning primary. Recompute direct and address closure, then repeat with references in the newly included routines.

| Pass | New indexed destinations | Newly included primaries | Total candidates | Outside | Indirect sites |
|---|---:|---:|---:|---:|---:|
| Conditional bridges | 4,308 | 5,975 | 41,234 | 96 | 74,142 |
| Newly available references | 11 | 13 | 41,247 | 83 | 74,177 |

**Second-pass boundary** — 41,247 indexed primaries have a candidate path under these rules and 83 in .text remain outside. All 83 are listed below and revisited in the [third pass](#third-pass-through-the-83-residual-routines). This broad result includes unconfirmed pointers and transitive callees. It answers where to look. It cannot establish that the paths are active, that any indirect call is resolved at runtime or that the port is behaviorally equivalent. Check missing entry points, table-relative dispatch, stops at calls, compiler support and alternate versions before excluding any routine.

| Remaining set | Count | Primary entry RVAs in hexadecimal |
|---|---:|---|
| No incoming edge in this set | 10 | `00dcea0`, `00de210`, `00e1040`, `03738c0`, `03ee500`, `03ef9b0`, `0532a00`, `09c25e0`, `09c2e30`, `09c3e50` |
| No incoming edge in this set | 10 | `09c40e0`, `09c4120`, `09c4240`, `09c48d0`, `09c5470`, `09c5530`, `09c5ca0`, `09c9590`, `09c9720`, `09cc2b0` |
| No incoming edge in this set | 10 | `09cc3d0`, `09ccb80`, `09ccbd0`, `09ccc40`, `09ccc90`, `09d05d0`, `09d14a0`, `09d1580`, `09d5be0`, `09d6400` |
| No incoming edge in this set | 10 | `09d64e0`, `09d6900`, `09d6af0`, `09da110`, `09daf30`, `09db000`, `09db080`, `09db8f0`, `09de4a0`, `09de560` |
| No incoming edge in this set | 10 | `09df9f0`, `09e1c60`, `09e61a0`, `09e6250`, `09e7e00`, `09e9960`, `09ea1e0`, `09f0740`, `09f0f20`, `0a31400` |
| No incoming edge in this set | 10 | `0a34600`, `0b9dd40`, `0d46330`, `0d46340`, `0d464c0`, `0d8bf90`, `0d8bfc0`, `0d8c001`, `0d8c042`, `0d8c083` |
| No incoming edge in this set | 2 | `0d8c0c4`, `0d8c110` |
| Reached from another residual primary | 10 | `00dcec0`, `00e0440`, `0100c40`, `0101cc0`, `01705e0`, `01f1140`, `01fb680`, `020eed0`, `020f520`, `021f5c0` |
| Reached from another residual primary | 10 | `02202c0`, `022dbf0`, `022e410`, `02468c0`, `0247710`, `024f520`, `024fcd0`, `0265180`, `0265a40`, `09da0d0` |
| Reached from another residual primary | 1 | `0d46540` |

### Third pass through the 83 residual routines

[Selection table](#method-selection-in-the-four-initializers) · [GB202](#gb202-selector-experiment) · [Internal methods](#internal-resource-methods) · [Power manager and queues](#power-manager-queue-selection-and-components) · [Component construction](#power-component-construction) · [Transition results](#device-power-transition-results)

**[D/V] Long dispatch initializers** — rerunning the conditional scan with a 64 KiB bound in place of 4 KiB, still stopping at the next unwind range, connected 48 of the 62 starting points and 18 further callees. Four routines materialize 48 distinct addresses at 57 sites. The original bound stopped in the middle of their method selection logic. The resulting set covers 41,313 primary ranges for discovery, leaving 17 outside. There are 74,263 indirect instruction sites in this set. Address selection alone cannot identify which device or feature uses the method.

| Unindexed entry VA | Next indexed VA, exclusive bound | New primary targets | Example address formation |
|---|---|---:|---|
| `141758ae0` | `14175ac80` | 1 | `141759af7 → 1403738c0` |
| `1417aeed0` | `1417b0ab0` | 42 | `1417b09ca → 1409c25e0` followed by a conditional choice and store at +ff8 |
| `1417be8c0` | `1417c1160` | 4 | `1417c099d → 1403ee500` and `1417c09a6 → 140a31400` |
| `14180e140` | `14180fa70` | 1 | `14180f14c → 140b9dd40` |

**[A/D] Accounting for the other 17** — the Windows guest's REA inspection confirms the primary starts. The following counts use the matching 621.01 PE and exclude chained entries when parsing handler fields. The first three rows below account for 14 more primary ranges. The last three have a known body but no proven incoming path here.

| Additional evidence | Count | Resolution |
|---|---:|---|
| Exception and unwind metadata | 10 | The handler RVAs in 13,753 unwind records select `1400dcea0` and nine select `1400de210`. Both call `1400dcec0`. Seven distinct scope filters, `140d8bf90` through `140d8c110` from the residual list, are referenced by scope records. For example `14108b008` identifies the handler and five filters for `1400e5de0`. Keep these support paths separate from GPU callbacks. |
| Conditional branch outside an indexed function | 3 | The branch at `140d463b2` selects `140d464c0` in the memory-fill implementation. This brings in `140d46540` and `1400e0440`. An index following only unconditional transfers missed the branch. |
| Indirect switch in an unindexed function | 1 | `140534fd0` reads +8ec and dispatches values 2–8 through seven RVAs at `140535058`. 2, 5 and 6 test the existing +898, 4 updates +897 and +898 first, 7 goes straight to the call path, 8 updates only +898 and 3 returns. Tail jumps at `14053501f / 5040` reach `140532a00`. |
| Open incoming edges | 3 | `1400e1040` handles floating-point cases with a call to `1400e1430`. `140d46330` and `140d46340` are five-byte relative jumps to `140d46580` and `140d46380`. The outgoing jumps do not establish a caller. No missing graphics interface follows from these three bodies. |

**Incoming-reference check [D/V]** — for those three entry addresses the matching PE yielded no absolute pointer, RVA outside the exception directory section, short branch, or direct near call or jump. Scanned executable sections for 32-bit relative displacements with zero through eight trailing bytes and checked instruction boundaries. Two candidates at `1400d0fe8` and `1400e101c` were literal operands. The third at `140b0a8f6` spanned a branch operand and a move. All three entries have padding before them. Computed addresses, indirect selection and entries through a different offset remain open. Do not count any of the three as confirmed dead code.

**Boundary after this pass** — 41,327 of 41,330 indexed primaries have a candidate path or structural reference. Of the 83 previously listed, 66 came from longer initializers, ten from unwind and exception handling, three from a conditional branch, one from a switch, and three still lack an incoming path. The count includes metadata-only references and compiler support. It cannot be used as a measure of functional parity.

#### Method selection in the four initializers

**[E/V]** — executed the four 621.01 x64 initializers in Unicorn 2.1.4 against zeroed synthetic objects. Each used a separate stack and a sentinel return address, with no device or external calls. A and B below are decimal WORD values at +10 of the objects in RDX and R8. For `141758ae0` the objects come from +88 and +90 of RCX instead. `1417aeed0` uses B. Scanned every pair 0–95 in each initializer, **36,864 executions**. All 48 targets occurred, each in one destination slot. For each row the selected pairs exactly equal the product of the two sets. The ranges apply only within this input grid. A and B are internal selectors. No value has been assigned to the live RTX 5090 from this experiment.

| Entry VA | Destination slot | Selected A | Selected B | Pairs |
|---|---|---|---|---:|
| `1403738c0` | +218 | 0–69, 72–95 | 2 | 94 |
| `1409c5ca0` | +ef8 | 0–95 | 77–78 | 192 |
| `1409c3e50` | +f00 | 0–95 | 77–78 | 192 |
| `1409c48d0` | +f08 | 0–95 | 77–78 | 192 |
| `1409ccc40` | +f10 | 0–95 | 59–71, 77–78 | 1,440 |
| `1409ccb80` | +f18 | 0–95 | 59–60, 63–64, 77–78 | 576 |
| `1409f0740` | +f20 | 0–95 | 37–47, 51–57 | 1,728 |
| `1409f0f20` | +f20 | 0–95 | 0–36, 48–50, 58–95 | 7,488 |
| `1409cc3d0` | +f28 | 0–95 | 0–36, 48–50, 59–95 | 7,392 |
| `1409d64e0` | +f28 | 0–95 | 42–47, 51–58 | 1,344 |
| `1409ea1e0` | +f30 | 0–95 | 58–60, 63–71, 77–78 | 1,344 |
| `1409cc2b0` | +f38 | 0–95 | 59–71, 77–78 | 1,440 |
| `1409d6400` | +f38 | 0–95 | 42 | 96 |
| `1409e7e00` | +f38 | 0–95 | 58 | 96 |
| `1409d6af0` | +f40 | 0–95 | 42, 58–71, 77–78 | 1,632 |
| `1409d5be0` | +f48 | 0–95 | 42, 58–71, 77–78 | 1,632 |
| `1409df9f0` | +f50 | 0–95 | 65–69 | 480 |
| `1409e1c60` | +f58 | 0–95 | 65–69 | 480 |
| `1409c4120` | +f60 | 0–95 | 77–78 | 192 |
| `1409c9590` | +f60 | 0–95 | 59–60, 63–64 | 384 |
| `1409e61a0` | +f60 | 0–95 | 58 | 96 |
| `1409d05d0` | +f68 | 0–95 | 59–60, 63–64, 77–78 | 576 |
| `1409e9960` | +f68 | 0–95 | 58 | 96 |
| `1409ccbd0` | +f70 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409ccc90` | +f78 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409d1580` | +f88 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409d14a0` | +f90 | 0–95 | 59–60, 63–64, 77–78 | 576 |
| `1409c4240` | +f98 | 0–95 | 77–78 | 192 |
| `1409c9720` | +f98 | 0–95 | 59–60, 63–64 | 384 |
| `1409e6250` | +f98 | 0–95 | 58 | 96 |
| `1409c2e30` | +fa8 | 0–95 | 58 | 96 |
| `1409db8f0` | +fa8 | 0–95 | 59–71, 77–78 | 1,440 |
| `1409c5470` | +fb0 | 0–95 | 77–78 | 192 |
| `1409da110` | +fb8 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409de4a0` | +fc0 | 0–95 | 77–78 | 192 |
| `1409db000` | +fd0 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409db080` | +fd8 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409daf30` | +fe0 | 0–95 | 59–60, 63–69, 77–78 | 1,056 |
| `1409c40e0` | +fe8 | 0–95 | 77–78 | 192 |
| `1409d6900` | +ff0 | 0–95 | 42–47, 51–71, 77–78 | 2,784 |
| `1409c25e0` | +ff8 | 0–95 | 58–71 | 1,344 |
| `1409c5530` | +1008 | 0–95 | 77–78 | 192 |
| `1409de560` | +1010 | 0–95 | 77–78 | 192 |
| `1403ef9b0` | +388 | 37–47, 51–57 | 0, 2–95 | 1,710 |
| `140a34600` | +388 | 0–36, 48–50, 58–95 | 0, 2–95 | 7,410 |
| `1403ee500` | +390 | 37–47, 51–58 | 0, 2–95 | 1,805 |
| `140a31400` | +390 | 0–36, 48–50, 59–95 | 0, 2–95 | 7,315 |
| `140b9dd40` | +2f8 | 42–47, 51 | 0–95 | 672 |

**[D/E] Adjacent methods select independently** — at `1417c093e–094e` the initializer chooses +388, then at `1417c099d–09ad` chooses +390 with a different mask. At B = 2, increasing A from 57 to 58 switches +388 alone. Increasing A from 58 to 59 switches +390 alone. B = 1 selects neither of these pairs. In contrast, the two +f20 targets in the other initializer depend on B alone. Compare **each installed pointer** on the actual object, including default paths. Substituting a single chip-family test for the whole table loses these combinations.

**W05 · address width** — the PE import at `140e5d5c0` is ntoskrnl!MmHighestUserAddress. `1400fb760` reads it, and `1401705e0` computes one plus the bit length of that value minus one (subtract before taking bit length). Both +388 implementations compare this width with the position of the lowest set bit in the QWORD at second argument +4d8, using 64 if empty.

- `1403ef9b0` can sign-extend the value at the third argument to the derived width when the bit position meets the threshold. Below it, modes 0 and 4 at first argument +efc select 48 bits, 2 and 3 select 49.
- `140a34600` uses 57 bits on the eligible path at `140a34670`. Below threshold it reports diagnostics and leaves the value unchanged. The two +390 methods each handle selectors 0–15 and distinguish missing output (3dh) from invalid selector (1fh).
- The [port's Ver3 index calculation](src/nvidia/src/mmu.rs#L384) extracts bits through 56. It has no corresponding width-selection step there. Index extraction and in-place normalization have different contracts. Resolve actual caller, installed method, original input, mutated output and first consumer before marking this a port error. Test threshold − 1, threshold and an empty mask, preserving high bits in the comparison.

**Constructor cross-check [A/D]** — the same internal selector can arrive in different registers. Join by lookup identity and object, preserving the order used by each constructor.

| Constructor | A source | B source | Initializer call |
|---|---|---|---|
| `141761590` | Embedded +40 via +88 | Embedded +58 via +90 | `14176174a → 141758ae0` |
| `1417b0ab0` | Lookup 34a6d6h | Lookup 74bc71h | `1417b0ded → 1417aeed0` |
| `1417c1160` | Lookup 74bc71h | Lookup 34a6d6h | `1417c1416 → 1417be8c0` |
| `14180fa70` | Lookup 74bc71h | Lookup 34a6d6h | `14180fd2e → 14180e140` |

#### GB202 selector experiment

**[A/D/E/V]** — `1417616f1` constructs the first embedded object via `141792810`. Its table `140ef4080` points to a record with ID 74bc71h at +4. `141761708` constructs the second via `141792850`, table `140ef4048`, ID 34a6d6h. The first calls `1402cab80` to write the WORD at +10. The second uses `1402cadc0` for its +10. Both have separate +12 calculations. This identifies the origin of the selectors and explains the reversal in the constructor table.

Emulated both WORD writers with A5A5h sentinels. For architecture numbers 16h–1ch and implementation numbers 0–15, 34 of 112 pairs wrote a selector. The remaining pairs preserved the sentinel. For 1bh, implementations 2, 3, 5, 6, 7, 11, 12 yielded decimal 65–71 respectively. The [port's synthetic GB202 boot-ID test](src/nvidia/src/gpu/chip_arch.rs#L123) supplies 1bh and 2. That pair writes **65** at `1402cacdd`. For the second writer, inputs 1/2/3 wrote 0/1/2. Inputs 0 and 4 preserved the sentinel. This experiment uses synthetic inputs to the isolated writers.

**Replay with 74bc71h = 65** — reran the four initializers using the caller-specific argument order and all three written values of 34a6d6h. The table below counts only targets from the earlier 48, even when other methods are installed.

| Initializer | Observed selected subset |
|---|---|
| `1417aeed0` | Same 19 targets for all three variants at +f10, +f20, +f28, +f30, +f38, +f40, +f48, +f50, +f58, +f70, +f78, +f88, +fa8, +fb8, +fd0, +fd8, +fe0, +ff0 and +ff8. Use B = 65 in the [selection table](#method-selection-in-the-four-initializers). |
| `1417be8c0` | At 0 and 2, +388 selects `140a34600` and +390 selects `140a31400`. At 1 they instead select `1406a58f0` and `1406a5700` outside the original set. The latter returns 56h after a diagnostic call. |
| `141758ae0` | Only variant 2 selected `1403738c0` at +218. |
| `14180e140` | No variant selected `140b9dd40` at +2f8. |

The union is **22 of 48** for this input family. The other 26 remain catalogued for other inputs. Do not infer an empty slot from absence in this subset. Verify actual constructor arguments, resolver ownership, selected object variant and first invocation before assigning any of these paths to a live GB202 workload.

**Source of the second selector [A/D/E/V]** — the [port probe](src/nvidia/src/gpu.rs#L119) reads BOOT_0 and BOOT_42 for [identity decoding](src/nvidia/src/gpu/chip_arch.rs#L26). The corresponding stock path makes another decision before populating the methods above. At `1401093dd → 14010d140`, R9 points to caller stack +80. That DWORD becomes argument eight at `14010967b–6b1 → 141761590`. It is encoded via `141792850 → 1402cadc0` at object +68. The nearby +78 local is a separate output. The four-field cache comparison at `14010947c–495` does not explicitly compare this selector. Check reuse as well as construction.

In the usual branch define R as the value returned by `1400ef7e0` for the given offset. Use the first matching row. All constants inside the tests are hexadecimal.

| Test in `14010d140` | Raw | Encoded | Effect for first selector 65 |
|---|---|---|---|
| Input byte +1160 or +60 set | 3 | 2 | Override also clears the architecture source here. Do not combine it with a normal GB202 read. |
| R(4) masked with 30000h equals 20000h, or equals 10000h with R(8f020h) masked with 3000h equal to zero | 1 | 0 | +a38 uses `14000b5b0` |
| Byte +1158 set and R(a00h) bits 29–24 at least 16h | 2 | 1 | +a38 uses `14000b5b0`. The +388/+390 pair changes in the separate initializer above. |
| Otherwise | 3 | 2 | +a38 uses `14067e330`. Enables the +218 choice above. |

**Check** — emulated `14010d18b` up to `14010d33e` with synthetic reads and a diagnostic stub. All 1,024 combinations matched the selector, separate fifth output and read sequence. Varied +1158, architecture 0/15h/16h/1bh, both two-bit fields, four paths (ordinary, +60, +1160 alone or with +1161), and zero/nonzero +1150. The ordinary branch consults 8f020h only for the 10000h case. The port's identity tuple alone cannot distinguish the three outcomes. Verify any equivalent branch outside the probe, cache hit, actual inputs and indirect call destinations before treating a candidate method as missing.

#### Internal resource methods

**W03 / W06 [A/D]** — these comparisons use the [selected targets](#method-selection-in-the-four-initializers) as the lookup key. Slot numbers here belong to these objects only. The 621.01 methods establish behaviors to compare. A missing public callback or a live GB202 difference cannot be inferred from these internal routines alone.

| Slots | Stock work | Port comparison to make after identifying the caller |
|---|---|---|
| +218 | `1403738c0` checks the +2618 object, gates early exits, calls `1400faaf0` with a conditional choice of inputs, then checks readback and a second predicate via `14012c110`. Timeouts report different IDs 9 and 10 with return 65h. | Distinguish the two readiness tests, skipped path, initialization order and first failed stage. Exact device operation remains open. |
| +2f8 | `140b9dd40` selects static pointers by identifier, first consulting owner predicates. Fallback can use +300 and +1e8 with selector 4. | Establish consumer and identifier namespace. Check unsupported ID, empty output and fallback separately. |
| +ef8, +f00, +f08 | Compares available instances at +21c, reports bit 10 and can return 40h on disagreement. +f00 uses the result when changing fields at a5d0h. +f08 sets bit 9 there. | Capture active instance set and the read before each update. Compare error handling and unrelated bits held constant. |
| +f10, +f18, +f70, +f78, +f88, +f90 | Two 0x90-stride record arrays at +8740/+8778, counts +8758/+8780. +f70 translates a set bit in +8768 to a dense ordinal. +f78 validates active records and combines low nibbles. +f88/+f90 search half-open ranges via +f10/+f18. | Compare sparse masks, first and last address, just past end, disabled record and empty array. Distinguish failure 1fh from 57h and check which outputs changed. |
| +f20, +fe8, +fb0, +ff0 | +f20 can read descriptor +48 or extract bits 15:13 plus one from selector 38ch. +fe8 supplies 1, that result minus one and Fh. +fb0 sums instances with doubling in mode 16h. +ff0 scales a sum with +f20 and descriptor +20 and rejects zero multiplier. | Check count, ordinal ceiling, scale and width separately, including an empty or partially active instance set. |
| +f28, +f38 | Two +f28 variants select masks for inputs through 14, returning zero above. +f38 supplies fields at 0, 8, 10h, 14h and 18h, ending in 603h. `1409d6400` masks the third field to 21 bits, the other two to 24 bits. | Test bits 21–23 separately and match each mask to its selected reader. Check null and missing-context results. |
| +f30, +f40, +f48 | +f40 caches three fields. +f48 passes cached values plus input, while +f30 queries two widened outputs with an argument shifted by ten. A missing +39e8 can produce zero versus 40h. | Compare cold/warm state, request order, failure and recalculation after configuration changes. |
| +f50, +f58, +f68 | +f50 compares bits 0 and 6 at 9a052ch. +f58 combines bit 0 with a second query. +f68 variants set bit zero through different object and register paths. | Identify owner, access path and source of truth for the two predicates before inferring a single feature flag. |
| +f60, +f98 | Paired ordinal and set-bit translations. One pair is gated on mode 16h, one always maps via the mask, and one handles the first missing bit among 0–3. Some failures restore the original output. | Test round-trip identity on enabled members, holes, equal counts, missing positions, out-of-range values and error writeback. |
| +fa8, +ff8 | +fa8 variants test exactly one bit in mask 18h or 180h. `1409c2e30` also rejects an all-ones second read. +ff8 evaluates both +fa0 and +fa8, requiring the first and either a false second result or byte +87e9. | Check both read counts, all-ones readback, the two mask groups and the override flag. |
| +fb8 | `1409da110` handles two indexed groups of packed 16-bit samples, overflow extension, deltas and persistent flags. | Compare initial sample, repeated value, wrap, two simultaneous groups and reinitialization. Do not equate this to a WDDM fence without an owner link. |
| +fc0, +1010 | +fc0 conditions byte +48 on the sign bit at +54. +1010 has eligibility tests involving +60, +87ea and a mode-dependent callback. `1409da0d0` also writes +48 from a +fc8 result or +44/+45 flags. | Track the previous flag, every writer and the first reader on the same object. |
| +fd0, +fd8, +fe0 | Common +530 dispatcher with type 5, 32-byte records and codes 1ah, 19h or 1bh/18h. +fe0 can clear +86b7. | Verify event order, payload widths, reset and aggregation policy. Keep the surrounding owner separate from the WDDM notification namespace. |

**Mask traversal** — `140532a00`, reached by the switch in the [third pass](#third-pass-through-the-83-residual-routines), queries selector 80h with bounds 0–63. The observed loop consumes low 32 mask bits, checks each index via +750, uses a record of stride 0x14d8 and index at +146c, then calls resource +808 through the +8d0 table. Establish the resource kind before relating this to engine enumeration. Check sparse membership and an empty result.

**Variant-specific calculations [D]** — among the 18 additional callees, two are the width and +fc8 helpers described above. The other 16 form a related family. `140100c40` dispatches configuration by tag 6–21. `140101cc0` dispatches range calculations by tag 8–21. Preserve the tag, input layout and operation when comparing results. The owner and GB202 applicability of each specific tag still require proof.

| Tag | Configuration VA | Range VA | Decision to distinguish |
|---:|---|---|---|
| 7 / 8 | `1401f1140` / `1401fb680` | Outside this residual group | Similar products, four-byte shift in source layout. Combined product shifts right four. |
| 13 | `14020eed0` | `14020f520` | Subtracts field +38 from a product, shifts two terms separately then adds. |
| 14 | `14021f5c0` | `1402202c0` | Includes twice the +64 field before multiplication by input[1] and right shift. |
| 15 | `14022dbf0` | `14022e410` | Unshifted product, inline normalization, possible early pair (1,0). |
| 16 | `14024f520` | `14024fcd0` | Unshifted product with an additional even-count correction at `14024ff80`. |
| 19 | `1402468c0` | `140247710` | Allows fffh in some configurations. Early pair or a specialized 64/32-count adjustment. |
| 21 | `140265180` | `140265a40` | Normalization via `1402664d0` and a related 64/32-count adjustment. |

The six range methods clear 0x4c bytes, scale size by 1024 and form eight intervals. Selectors 0, 1–2, 3–6 and 7–14 choose whole, half, quarter and eighth groups. Check −1 and −2 outputs separately and include values where rounding before a sum changes the result. Treating the paired methods as interchangeable would drop the early-return and correction branches.

#### Power manager, queue selection and components

**P15–17 / C16 / Y11 [A/D]** — adapter +ba8 is shared by component reporting, the worker wait set and the decision to queue work. It leads to two different objects. Reusing offsets across them gives incorrect results. For example, +48 on the first table reads a predicate. On the second it records a component state.

| Owner | Source of pointer | Table and role |
|---|---|---|
| Outer power manager, M | `14193987c → 141896240` then stored at adapter +ba8 | `140e97f40` installed at `141892faf`. +20 → `140010fd0` yields M +860. |
| Component manager, C | Embedded at M +860. Constructor call `141893223 → 141890520` | `140e97d28` installed at `14189053c`. Count C +14, record pointer C +18, stride 0x1d8. C +50 starts at 2. |

**Creation** — `141939735–797` tests adapter +bd0 low three bits, +c04 bits 0/4/31, +1d0 and `141899ff0` before retrieving mode via `1418998d0` and configuration via `141894990`. Nonzero mode, either configuration Boolean or a fallback predicate can allow creation. Further policy at `1419397be–83f` can force mode zero and set +1fd90. An existing M can be destroyed and cleared before replacement. The 0x1d08-byte object requires auxiliary +510 and successful +18 initialization. Failure can destroy it, clear +19ec bit 8 and yield C000009A. On success that bit is the inverse of M's +50 predicate.

**Power manager mode [D]** — after the initial gate at `1418998e5–924`, `141899925–b32` combines the following bits. T means +c190 masked by 07000000h equals 01000000h. H is the predicate `140e4fca0` on +4ab0, assumed stable. K means +4ac8 bit 2. L means either of +4acc bits 0–1 or +4ac4 bit 3 is set. R is response bit 12 from control 2080a702h. That query failure substitutes zero. Bit 13 is copied into +1fd90 separately.

| Mask | Set when |
|---|---|
| 01h | +bb8 bit 17 |
| 02h | Either low bit of +bb4, T, +c04 bits 0 and 2 set with bit 31 clear. Exclude cases where H and either L or the pair (+4abc zero, K set) hold. |
| 04h | +bf4 bit 0 clear, K, T and R |
| 08h | +bf4 bit 0 set and R |
| 10h | +bf4 bit 0 set and the input byte in DL nonzero |
| 20h | Unsigned +45a8 below 170h, and either K or the conjunction of H, L, +c04 bit 0 and T |

**Configuration [D]** — `141894990` also uses control 2080a703h, including its reply at +c, and a separate 2080a702h query. Check both configuration outputs, the extra +1d0 = 2 gates, the primary case setting +bb1 and the secondary case setting +4ac0 bit 27. Fallback `1418aea70` depends on nonzero configuration, the method at +1b0 on the +1980 object and global `1413f4718` bit 0 or 1 selected by adapter method +2a8. A zero mode mask alone cannot rule out creation.

**Mode check [E/V]** — emulated `141899925` through the mask result at `141899b32`. Tested all 65,536 combinations of 16 binary inputs, using representative set/clear values for +bb8, +bb4, T, H, K, L, +4abc, +c04 bits 0/2/31, +bf4, DL, +45a8 (16fh or 170h), control success and response bits 12/13. Stubbed calls with fixed predicate and response values, including failed queries with nonzero payloads. The mask and +1fd90 matched on every case, with 40 distinct masks. This omits the initial gate and later overrides. Compare the effective mask, configuration and resulting manager on the same boot as the queue trace.

**Component reporting** — `140df8260` tests adapter +68 or a nonnull +1c8 object with +3260 bit 26. The first path via `140df8180` requires byte +c11 and one of three conditions — nonzero DWORD +19c8, nonzero byte +19d8, or +c04 bits 0 and 1 set with bit 31 clear. The second obtains the display pointer at +5268 via `1400a41d0`. This predicate affects both query and action paths.

| Key | Stock 621.01 behavior | Port and paired check |
|---|---|---|
| P15 · QAI 6 | `141955880` starts with count zero. Ineligible or absent M can succeed with zero. C +50 method → `14009e690` requires both a count and an array. When unready C +60 → `141890580` gets the adapter and +1fc80/+1fc84. Failure propagates. On success C +38 → `14009e680` reads count. | [2467](kernel-wddm/src/dxgk.rs#L2736) supplies zero. Compare first and second query, allocation failure, unready and absent manager. A matching zero alone does not establish which branch ran. |
| P15 · QAI 7 | `1419555e0` clears 0x150 bytes and can return that empty result successfully when ineligible. Otherwise needs four input bytes. Low WORD selects a record. `140de4570` resolves the record and `141890490` confirms descriptor +58. Invalid size, index or absent record returns C000000D. | [Port](kernel-wddm/src/dxgk.rs#L2992) rejects the query. Check exact written extent, validity of high-word variations, first and last component and invalid index. |
| P16 · F-state | `140e2ea70` checks eligibility, M, low WORD index and signed state below two. C +48 → `140de45c0` rechecks count and state, then stores a DWORD at record +0. | No [registration](#callback-matrix). This method establishes a record update only. Look for the next reader before inferring clock change, hardware gating or wake. |
| P17 · runtime control | `1418afd00` returns C00000BB if ineligible and C000009A for absent M. Unknown GUID can succeed. `140e792e0` sets C +10 through +18 when ready. `140e792f0` clears it via `1418917d0` then can call owner +28 with 2 and 11h. `140e792d0` invokes `141891740` which can set the byte, call `141890f00`, set C +50 to 1 then clear the byte. | Missing. Compare recognized, unknown and unready control requests, state after each callback, nested result and last owner. Keep [device power state](src/nvidia/src/wddm_state.rs#L1571) separate. |

**C16 / Y11 · identical backlog, different decisions [D/E/V]** — M +40 method → `140de7b60` returns zero when DWORD M +4c equals 1 and 5b4h otherwise. Both synchronization branches use this test. M +50 method → `14009ec80` reports whether byte M +1180 is zero. M +78 method → `14009ec60` reads M +340. These are the actual operands behind the [queue branches](#submission-queue-and-preemption-ordering).

- At `140e3aa4d–3aabf` adapter +1d0 equal to 2 forces direct submission. Otherwise backlog forces deferral. Without backlog, deferral requires M, adapter +250 clear, M +4c different from 1, and either M +1180 or M +340 nonzero.
- At `140e2d4e5–2d537` backlog forces deferred preemption. Without backlog, deferral requires M, M +4c different from 1 and M +1180 nonzero. This branch has no +1d0, +250 or +340 test.
- A discriminator with no backlog is M present, adapter +1d0 = 0 and +250 = 0, M +4c = 0, +1180 = 0, +340 = 1. Submission queues and preemption dispatches directly. With backlog and +1d0 = 2 the two decisions reverse. Check that earlier guards allow each combination before attempting live reproduction.

**Offline validation** — emulated both routing blocks with synthetic memory and redirected the five indirect call sites to the corresponding stock predicate code. Used the unsynchronized comparison block for +40 with its 5b4h default seeded. Tested all 128 binary combinations of the seven conditions above, including equivalent inputs where M was absent. All results matched the rules. 55 selected both direct, 34 both deferred, 38 direct submission with deferred preemption, and one deferred submission with direct preemption. These are branch tests before dispatch. They neither exercise the outer gates nor measure how often either route runs. Compare [port admission](kernel-wddm/src/dxgk.rs#L5742) and [preemption](kernel-wddm/src/dxgk.rs#L5903) with both orderings, including a signal arriving between the decisions.

#### Power component construction

**P15 / P16 [D]** — the port reports zero components. A stock count of zero can reflect eligibility, object lifetime or the selected component groups. When the count is positive, matching it still leaves record identities, ordering and dependencies to verify.

At `1418933c1–3d6` the embedded manager receives M as its owner. At `141890580` the base group depends on M's +58 method (`14009ec90`, byte +1b4). The display group depends on bit 26 at +3260 of the object from adapter method +1c8. For stable method results, let E be the result of adapter +270 and D the number of successful adapter +158 calls for indices 1 through the result of +160 inclusive. X is one when both M +1180 and M +1b6 are nonzero, zero otherwise. This uses the same M +1180 as the [queue decision](#power-manager-queue-selection-and-components). F comes from display method +3f0.

| Base | Display | Count at C +14 before allocation | Record types in array order |
|---|---|---|---|
| No | No | 0 | None |
| No | Yes | F + 1 | 1, 5 |
| Yes | No | E + D + 2 + X | 0, 3, optional 4, 5, 6 |
| Yes | Yes | E + D + 2 + X + F | 0, 3, optional 4, 1, 5, 6 |

**[E/V]** — ran stock instructions from `141890606` up to `14189086b` in isolation. Stubbed method results, diagnostics, successful allocation and zeroing. Used fresh zeroed counters and pointers. All 3,072 combinations agreed on total, D and F counters and the five group pointers at C +28/+38/+98/+40/+30. Inputs varied both group enables, both predicates for X, E in {0, 1, 5, 8}, all 16 presence masks for four candidates and F in {0, 1, 3}. This checks the arithmetic and layout only. Real eligibility and allocation are separate. Failure of `1418903d0` clears the total and returns C000009A.

**[D]** — `141890880–9b1` fills the ordinal at +10, sets +40/+44 to one, starts the descriptor at +58 with two and copies adapter +1fc80/+1fc84 into +78/+80. Compare type at +120, identity at +124, flags at +128 and name at +13c independently of the ordinal.

| Type | Identity and paired check |
|---|---|
| 0 | E records. `141890a10` uses zero-based identity and links each record at +158 of the object returned by adapter method +278. With X, dependency count +164 is one and +168 points to index E + D. |
| 3 | D records. `141890b60` preserves candidate index minus one across holes. With X, flag 10h is set, +78 clears and initial state +0 becomes one. |
| 4 | One record with identity zero when X is enabled in the base group, at index E + D. |
| 1 | F records. `141890cf0` obtains identity from display method +f98. Compare nonsequential IDs. |
| 5 | One shared record with identity zero, +58 set to one. It is last with only the display group and penultimate with the base group. |
| 6 | One final base record with identity zero. `141890c6f` calls M method +60. True substitutes adapter +c00 at +78 and clears +80/+88. False changes +58 to one. |

#### Device power transition results

**P08–11 [D/E/V]** — the lower operation can report success without reaching the selected transition. Stock `1400e7310` has three sequential calls at `1400e74a0 / 74b6 / 74ca`. The first return becomes the saved status. The other two can branch to cleanup without updating it. The distinction matters for tracing a power request that appears to succeed while work remains pending.

| Failed call | Reaches operation? | Observable result when only that call returns 2fh |
|---|---|---|
| `140006210` | No | False. Diagnostic tuple 24h, 2fh, operation. |
| `14011d520(0,4000h)` | No | True. Runs first-stage release. |
| `140106ef0(0,4000h)` | No | True. Records phase 2 without phase 1, then releases both earlier stages. |
| `140107110` on the common exit | Yes | Its result does not replace the saved operation status. |

**Offline experiment** — emulated `1400e74a0` up to `1400e7b72`, after outer lookup and entry notification. Seeded synthetic objects, zero diagnostics and optional fields, operation codes 1, 2, 4, 8, 10h, 200h and 400h, and all four combinations of +a41/+a42. Intercepted calls, first returning zero everywhere, then returning 2fh at one reached call site per trial. Verified the Boolean, diagnostic fields, phase order, first-stage release and exit notification. Of **367 trials**, 260 succeeded with phase 1, 56 succeeded without phase 1, 28 failed without it and 23 failed after it. These are controlled return-value substitutions. The actual callees' failure domains, hardware effects and live frequencies remain open.

**[D] Adapter entry and exit** — `1418973c0` and `141898510` require both bits of adapter +c2c mask 60h. Generic dispatch at `1418974dc` records M +be8 before the call, +bf0 on success, and reports 20000106h selector 5 with diagnostics on failure. Restore at `1418985fd` uses M +ea8/+eb0 and selector 3. With +1d0 equal to 1 and either M absent or +250 clear, restore can skip the lower call successfully. After a skip or failure, further conditions can still allow 08df000ch with 0x14 bytes. The [port DDI](kernel-wddm/src/dxgk.rs#L2558) records UID and action for logging and passes only the state to [the software setter](src/nvidia/src/wddm_state.rs#L1571).

**[D] Operation map** — the [initialized selectors](#adapter-power-selectors) feed the following lower branches, subject to the P09 override and P11 alternate provider. All codes here are hexadecimal. Track selection, entry and exit notifications, inner status, phase fields, returned Boolean and later actual power separately.

| Code | Lower decision and effects | Paired test |
|---|---|---|
| 1 | `1400e7666` checks +a41 first for `14012cfa0` and otherwise +a42 for `14012cee0`. +5534 progress masks 1/2 or 4/8 distinguish attempt and success. Both flags clear can skip both helpers. | Try neither, each alone and both. Compare restoration and stale work after previous failed suspension. |
| 2, 4, 8, 400 | `14012c5a0` with optional +5b78 object selection 2 except for 8, which selects 0. 4 and 400 bracket with +abe. 400 also sets +af1. The helper sets +a43, emits c1h via `140284080`, calls `14012c6d0(3,8)` and sets +a41/+546d even on failure. | Record failure after c1h, persisted flags and which restore branch runs next. |
| 10 | `1400e755a–7579` sets auxiliary +55, calls `140123190` and sets +a43. Helper result is ignored here. | Check caller success when nested work failed. Distinguish shutdown from ordinary sleep. |
| 200 | Selection 3. `1400f8280` result ignored, `14012c500` status retained. Pairs c1h and `14012c6d0(7,10h)` with the +a42 restore path. | Check missing optional object, both helper outcomes and the later c2h. |
| 10000, 20000, 40000, 1000000 | Can reach 730295h with 0x14 bytes. 40000 can skip on optional selection object +14. Failure tags 21h, 22h, 22h, 23h respectively. | Find callers before assigning these codes to any D-state. |

**Transition sequence [D]**

1. `14012c6d0` starts +e54 at one. Under +f81 it can select mode 2 via +5a0c == 1, mode 3 via +a64, argument bit 3 and clear +a60, or mode 1 through an object +8d0 callback. Check stage two and first error 17h independently. Next are +e8, `14012a9e0` with 25h or 5, stage three, +aaf set, +f0 and conditional `1401ba360`. Deep failure can retain the error, record 20h and invoke `14018ed90`.
2. `14012a9e0` sets +5478 and invokes +548 before direct work or coordinated enumeration. The latter derives a mask, counts eligible objects and processes selected members. Around `14012add0–12af50` +90 is bracketed by two calls with selector 9. Status 56h can be absorbed. At `14012b096` saved failures can take priority over the final result. Check surviving members after a mid-list failure.
3. At `1401ba456–1ba50c` the eight-byte request for `1403f5560` with selector 10004h includes flags for nonzero mode, mode 2, nonzero mode with action 7 and action masks 40h/80h. +69ed5 or a successful +128 predicate can skip the request. At `1401ba6da` command failure precedes auxiliary and retained callback failures. Verify actual routing before inferring a firmware exchange.
4. Restore through `14012cfa0` can check readiness via `140139570` and report failure while continuing. `14012c8f0` can return immediately for +e54 equal to one. Other paths accumulate progress masks 10000h through 80000h, perform gated mode-specific callbacks, invoke +f8, clear +aaf, invoke +c0 with 25h or 5 then +100. The +a41 route clears +a41/+546d/+a43/+a44/+e54 and emits c2h. Compare partial entry, restore with and without pending work and failure at each stage.
5. `140284080` filters event IDs and subscriber state, acquires a reference while enumerating, drops synchronization before delivery, remaps, checks per-event state, can clear a one-shot subscription and releases the reference. Count registrations, attempts, selected subscribers and delivered events independently.

**Component reporting versus delivery [D]** — `141890f00` checks eligibility, embedded +10 method and +50 method before calling `141891020` with the index from [C +40] +10. It increments C +48 on return. The inner path can skip the callback based on paired predicates or +3260 bit 26. If eligible it checks index, resolves a record, invokes interface +c8 with handle and index at `14189131f`, then sets record +4 without a return-value check. Track attempts, callback invocation, stored marker and effective state separately. C +48 is a counter, distinct from method +48 on C's table.

### Remaining work by subsystem

These are explicit coverage gaps. Record the first difference even when its effect is unknown. For a branch where both drivers agree, retain a coverage count and the normalized result so that a skipped branch cannot count as a match.

| Key | Start here | What remains to compare |
|---|---|---|
| W01 | [Initialization](kernel-wddm/src/dxgk.rs#L1798), [PCI](kernel-wddm/src/pci.rs), stock Add/Start/Stop/Remove at +008–020 | Version negotiation, PnP resources, PCI/BAR mapping, interrupt resources, device identity, service tables, board/VBIOS policy, startup ordering, stop, surprise removal, replug and unwind of partial starts. Include extra adapter types and failed service lookup. |
| W02 | [Firmware](kernel-wddm/src/firmware.rs), [GSP session](kernel-wddm/src/gsp_session.rs), [transport](src/nvidia/src/gpu/gsp_transport.rs) | Identify exact firmware, bootstrap, negotiated RPC versions, static info, message queues, ownership, sequence, retries, asynchronous events between replies, recovery, shutdown and warm restart. Compare actual traffic in both directions where observable. |
| W03 | [RM](src/nvidia/src/rmapi/mod.rs), [controls](src/nvidia/src/rmapi/controls.rs), [admin](kernel-wddm/src/admin.rs) | Expand E01–E05 into RM class/control, object graph and lifetime ledgers. Compare allocation/free/duplicate/share/map/unmap, notification, cache invalidation, forwarded versus local behavior and status translation. The [RM](analysis/closed-driver-621/rm-escapes-0500.md) and [KMD catalogs](analysis/closed-driver-621/kmd-escapes-0100.md) use 621.47. Recheck against 621.01. |
| W04 | [Allocation create](kernel-wddm/src/dxgk.rs#L3283), [open](kernel-wddm/src/dxgk.rs#L3523), [standard allocation](kernel-wddm/src/dxgk.rs#L4686) | Per-item flags, heap type, alignment, layout, compression/tiling, mip and plane metadata, partial-array rollback, description, placement and priority, budgets, residency, eviction, sharing, cross-adapter transfer, close and destruction. Include history allocations and high-memory pressure. |
| W05 | [VidMm and VidSch](analysis/closed-driver-621/wddm-vidmm-vidsch.md), [VA binding](kernel-wddm/src/hw_exec.rs#L1346) | Trace CPU aperture mapping, process isolation, page-size selection, root changes, PDE/PTE invalidation, fault replay and residency notifications. Reconcile segment counts by query type and observer. Compare physical backing and final memory contents after C09–C11. |
| W06 | [Hardware execution](kernel-wddm/src/hw_exec.rs#L600), S01–S15, C01–C16, Y01–Y15 | Reconcile each graphics, compute, copy, video and auxiliary engine's class list, context image, scratch and ZCULL resources, TSG, FECS event buffers, promotion, initial methods, preemption and teardown. Include concurrent process and second-launch cases. |
| W07 | [Display](analysis/closed-driver-621/wddm-vidpn-display.md), [display core](src/nvidia/src/gpu/display) | EDID, hotplug, connector state, VidPn cofunctionality, modes, present paths, multiplane overlay, scanout, flip queues, vblank, color and output timing. Separate render-only MTT results from physical-output coverage. Identify the first frame lost, throttled, duplicated or displayed incorrectly. |
| W08 | [KMD/UMD boundary](analysis/closed-driver-621/wddm-kmd-umd-boundary.md), [UMD contracts](analysis/closed-driver-621/umd-d3d-vk-contracts.md) | Identify the first consuming branch for every private field. Compare D3D11, D3D12, DXGI, OpenGL, Vulkan, CUDA, copy/compute interop, NVAPI, NVML, video encode/decode and process policy. Hold client binaries fixed for KMD attribution. |
| W09 | [Video](src/nvidia/src/gpu/video_falcon.rs), callbacks +338, +410/+418, A28/A29 | Determine advertised video and protected-output capabilities, session lifetime, format and hardware engine selection, failure and unsupported behavior. Use synthetic data for protected paths. |
| W10 | [Synchronization primitives](kernel-wddm/src/sync.rs), [DMA](kernel-wddm/src/dma.rs), [logging](kernel-wddm/src/klog.rs) | For each transition record lock order, IRQL, memory visibility, ownership, finite capacity, cancellation and cleanup. Follow workers, timers, callbacks, races during stop, repeated recovery, diagnostic payloads and lifetime of queued work. |
| W11 | Versioned callbacks +450 through +600 and adapter queries 30–47 | Hardware scheduling, virtual functions, partitioning, migration, dirty tracking, CPU events, hot update, display diagnostics and later interfaces. Classify by support and activation on the actual OS. Keep unreachable-on-this-profile findings in the register with evidence. |
| W12 | [Performance handbook](perf/perf.md) and [scoreboard](perf/scoreboard.md) | Establish wait breakdown, CPU submit cost, queue depth, GPU busy, power, memory traffic, completion and presentation cadence per scene. Attribute differences to traced driver mechanisms. No application-name behavior. |

## 7. Evidence and maintenance

### Verification order

| Priority | Investigate together | What clears the step |
|---|---|---|
| 0 | Freeze the 403 runs, current artifact identities, mode, table length, workload inputs and matched controls. Derive tests for Y01, Y08–Y09, C01–C05, Y11–Y15 and CloseAllocation before any change | Current failures reproduce offline with precise expected status, state transition and notification order. Preserve an independent success case for each. |
| 1 | Reconcile A03–A18, A24–A27, A32–A35, QAI, RM discovery and S01–S15. Run A01/A02 and P01–P05 measurement validation in parallel | One authority per adapter capability, clock source, engine relationship and memory size. A second stock observation validates each applicable model. Unknown consumers remain open. |
| 2 | Follow C01–C16 and Y01–Y15 as one lifecycle, with W02–W06 and W10. Revisit every caller that uses the same state or loses the same status | Work, data and fence outcomes agree across initialization, load, contention, deferred completion, error, reset, reuse and teardown. Verify no unexplained writes or lost work. |
| 3 | Verify P06–P18 and device events with outstanding work. Separate reports from effective policy and measured state | Change requests, handler order, asynchronous outcomes and independent state observations agree under equivalent conditions. Missing counters remain visible. |
| 4 | Complete remaining A groups, W01–W12, inactive/version-specific routes, every escape ID and unclassified image range | Each item has evidence of parity, a recorded justified difference, a demonstrated applicability exclusion or an explicit open issue. Open issues prevent an exhaustive claim. |
| 5 | Evaluate correctness and performance in the actual games | Correct images and pacing at the same quality, reproducible measurements and no outstanding correctness regressions. Keep only improvements in repeated median FPS. |

The order prioritizes experiments. Record newly found differences immediately even in a later-priority area. Resolve the shared producer and all dependent consumers before closing any symptom. Keep a distinction between missing logic, a branch reached under different conditions, an unsupported feature, volatile data and an intentional implementation choice.

### Difference-only trace contract

1. **Pair by cause.** For shadow comparisons keep the stock KMD on the physical card. Feed a software model independently constructed inputs and a mapped object graph. Installed-driver confirmation uses separate boots on the same GPU. The existing [observer](tools/observe_private.md) covers bounded interfaces. A general real-time command tee, a complete mock GPU and a paired hardware-bus trace have yet to be demonstrated.
2. **Observe both directions.** Include WDDM request and status, callback, private buffer changes, RM allocation/control/free, GSP RPC request/reply and unsolicited events, queue writes and visible PUT, doorbell, progress, wait/signal, interrupt/DPC, display, reset and power evidence. Name the observation point and counts of visible, dropped and unobserved events. Firmware-internal actions and physical changes require their own evidence.
3. **Keep the alignment causal.** Use boot, adapter, process, context generation, node ID, physical adapter, engine, channel role, queue, submission sequence and dependency links. Normalize handles, addresses and IDs only through verified creation and ownership. Compare addresses as allocation plus offset while preserving aliasing and lifetime. Compare PID/LUID to their local owner. Keep raw byte masks and independent dynamic checks. Never force a total order on independent queues.
4. **Retain differences only.** Compare in bounded memory. Discard matched messages and keep aggregate coverage, time distributions and dropped-event counts. Persist the first mismatched transition, compact changed offsets or field values when safe, request key, failing predicate, expected/actual status and digest of affected data. Count repetitions of the same difference. Do not save full replies, payloads, vendor assets, personal identifiers or complete matched transcripts. Missing, extra, reordered, late, duplicated and unobservable events need separate outcomes. Loss of observation invalidates that comparison.
5. **Go back to REA.** For each mismatch verify the image and containing function, follow callers and alternative implementations, reconstruct ownership, guard, failure, cleanup, final override and first consumer. Reproduce offline with both success and failure cases. Trace the same producer through all endpoints, including cached and uncached results. Independent captures must test the model on inputs outside those used to derive it.

### Test and release evidence

- **Offline** — validate structural and semantic oracles separately, run [callback checks](tools/check_wddm_callbacks.py) and [all six validation gates](tools/validate_all.ps1) before a new driver load. Archive build identities and update the handoff for each bounded VM test. On a hang, TDR, bugcheck or unexpected failure stop that experiment and inspect the matching debugger evidence before retrying.
- **VM correctness** — cold attach, idle desktop, direct/copy with content readback, compute, multi-queue and cross-process dependencies, repeated launch and exit, pressure, sleep/resume, display transitions and controlled recovery. Compare the image and object lifetime as well as return codes. Keep release measurements separate from instrumented runs.
- **Games** — stock 32.0.16.2101 and the same candidate on the same RTX 5090, MTT 1920×1080, uncapped, same settings, UMD, scene, resolution scale and display path. Run Cyberpunk 2077 built-in benchmark, Togges, Untitled Goose Game and Wobbly Life. Record D3D version, effective mode, limiter checks, identical warm-up, repeated medians, 1% lows, variance, frame content and in-world screenshots. Isolate any mode change in its own pair. Report speedup as candidate median divided by stock median. The >2× goal has no supporting result here.
- **Historical controls** — [earlier scoreboard](perf/scoreboard.md) gives Cyberpunk 20.727 vs 70.499 FPS on 2457 vs stock and Togges 61.67 vs 791.11 on 2458 vs stock. These are earlier builds. There is no new 2467 four-game comparison in this inventory. Keep rendering defects, missing captures and unmatched settings explicit. Publish the comparison and four-panel gameplay montage only with qualifying evidence.

### Provenance and ongoing ledger

- **[O] / [VM]** denote previously observed stock or guest behavior. **[A] / [D]** denote artifact metadata, source and instruction analysis. **[E]** denotes emulated instructions and **[V]** denotes offline validation. **Open** denotes unverified behavior. No new driver load, physical test or performance result is claimed for this document.
- Guest Codex used the read-only REA PE unwind inspector on the Windows DriverStore image. Preferred x64 VAs in this plan use base `0x140000000`. Stock size 102,231,272 bytes, SHA-256 `3f8d33495cabeb2fa11ebdcf0b12705e9ccfb4e53005324bcd86e9dea8ba2ab4`. Identity and boundaries come from REA. Control flow derives from disassembly of the matching image and comparison with pinned Rust sources. A call target alone cannot prove an effect inside firmware.
- Port 2467 signed SYS SHA-256 `ebfc3b84573c348a78c5c23ec8abad8c1c1afc973f81aad518d46ccce6bdb085` per [installed evidence](analysis/closed-driver-621/wddm-submission-audit.md#installed-build-2467). Source links refer to the checkout pinned in section 1. Keep the source revision and deployed binary identity separate.
- Baseline differences-only file `privatePeer467.diff` SHA-256 `db683ef723ca0ddbd1afe41fc3397ee3470bb68fb018b88281b3869b0dcec9ee`. The range ledger is self-contained. For each input expand a single offset to one byte, use exclusive ends for spans, reject overlap, and merge adjacency. Count intersections with T, Q, N and R independently. Reproduction instructions are in [the observer guide](tools/observe_private.md#compare-the-same-full-nvdx-query-across-boots).
- **[V] Checks for this inventory** — re-expand all B rows, require exact equality with the paired mask, verify all four overlap counts per row, group totals and links, compare each of the 192 slots to the callback CSV and current Rust bodies, and reconcile all 666 nonzero escape IDs. Those checks establish inventory integrity. Offline checks also exercise root sizing, power selectors, engine progress and submission queue consumption. Live paired semantic tests remain open.
- **[V] Second-pass checkpoint, 2026-12-16** — `tools/validate_all.ps1` passed all six gates in the Windows guest, including 8 ABI tests, 113 core tests, SYS build, PE checks and 7 gate self-tests. The callback checker passed 101 assignments. The ledger check reconciled all 71 review keys, all 18 paging operation numbers, 36 corresponding method addresses across three tables, both 60-entry engine tables and the 83 remaining RVAs. No change to the installed driver or new live gameplay run was part of this checkpoint.

**When another difference appears**, append it here immediately. Use its existing key where possible, such as a B range, subsystem row, callback offset, query type, escape ID or image RVA. Give a new run its own sample key. Preserve older evidence and link related keys. Record the first divergent operation before adding secondary effects. Closure requires repeat evidence, including a negative case, or an explicit documented reason the behavior should differ.

| Run and key | Mode and preconditions | Stock VA and action | Port source and action | First different input, result or effect | Evidence and confidence | Related keys and owner | Next test or closure proof |
|---|---|---|---|---|---|---|---|
| 2467 · Y01 | Interrupt state 0 on V2/V3 | `14187c41f / 14187c8ad` passes enable | [Rust](kernel-wddm/src/dxgk.rs#L2537) passes disable | Boolean argument reverses the request | [A/D] WDK and both implementations | Y02–04, interrupt control | Open. Exercise enable/disable and source selection, then observe delivery where negotiated. |
| 2467 · C09a | Synthetic 513 PTEs, adapter 0 | `1419a03bf` returns 8192 bytes and 1024 entries | [Rust](kernel-wddm/src/dxgk.rs#L3672) returns 4104 bytes and leaves 513 | Alignment and count writeback | [E/V] [4,097 cases](#root-page-table-size-and-writeback) | C09b, VidMm | Capture real requested counts and next bind. Control with 512. |
| 2467 · B401 | Baseline +cdda | `1419563cd` reads +d010, updated by map and unmap | [Map state](src/nvidia/src/wddm_state.rs#L1673) lacks the run-byte counter | One changed byte in the QWORD | [O/D] [counter producer](#root-binding-and-cpu-aperture-accounting) | A34, CPU aperture | Query before, between and after matched operations to attribute the observed byte. |
| 2467 · Y12 | Outstanding valid record, ordinary threshold reached | `14196e830` returns true, caller clears bit 0 | [Port](kernel-wddm/src/dxgk.rs#L2590) writes 1 | Responsive differs | [D/E/V] [864 cases](#progress-and-recovery-callbacks) | Y13, engine progress | Verify live branch, elapsed time and an idle control. |
| 2467 · C16 | Deferred submission, preemption and submission | `140e39310` consumes both markers in order | [Port](kernel-wddm/src/dxgk.rs#L5903) keeps preemption separately | Queued representation and consumer differ | [D/E/V] [288 cases](#submission-queue-and-preemption-ordering) | C01–02, Y11 | Compare same-engine and sibling-engine ordering, plus failed dispatch and cancellation. |
| 2467 · P09 | Successful mask lookup, either +a8a value | `1418c35a0` initializes six selectors | P06–09 software transition | No equivalent selector dispatch established | [D/E/V] [1,024 masks](#adapter-power-selectors) | P01, P07–10, power | Verify actual branch and downstream operation with independent power telemetry. |
| 2467 · C16 / Y11 | No backlog and only M +340 requests deferral | Stock can queue submission and immediately dispatch preemption | [Port](kernel-wddm/src/dxgk.rs#L5903) tracks preemption separately | Power-dependent ordering needs a paired check | [D/E/V] [128 route combinations](#power-manager-queue-selection-and-components) | C02, P15–17 | Trace the real manager state, backlog and both dispatch times. |
| 2467 · P15 | Eligible manager, sparse component set | `141890580` builds ordered records with source identities | [Port](kernel-wddm/src/dxgk.rs#L2736) returns zero | Fixed count and rejected descriptors | [D/E/V] [3,072 layouts](#power-component-construction) | P16–17, QAI 6–7 | Pair count with all descriptor queries, state requests, callback and clock evidence. |
| 2467 · P10 | Second or third entry call fails in isolation | `1400e7310` can preserve success while skipping the operation | [Port](src/nvidia/src/wddm_state.rs#L1571) stores software state | No comparable transition evidence | [D/E/V] [367 trials](#device-power-transition-results) | P06–09 | Distinguish return status from phase, actual work, restore and measured hardware state. |

## 8. Implementation and validation log

Sections 1–7 preserve the 2467 comparison. Entries here track changes and testing on later revisions. Source line references in the original inventory use [the 2467 tree](https://github.com/nvdriver/nvdriver-windows/tree/87b0d5c2f1aa2bb060c30740a173f93bfe40c58d). Reproduce a difference on the current revision before declaring it open or fixed in a later build.

### C09a · root table sizing · 2026-12-17 UTC

**[A/D]** Rechecked 621.01 on the guest via REA. The width of the operations matters. At `1419a03bf–3db` count 1ffffe01h gives 4 GiB and 20000000h entries after rounding. Input 20000000h itself gives zero for both outputs because the byte conversion wraps at 32 bits first. Build 2467 gives 0xfffff008 and 0x100000000 bytes respectively, leaving both counts unchanged. These are arithmetic boundary tests only.

**[D]** The wrapper initializes a zero size, checks the adapter and obtains a memory service before using its +30 method. A missing service can leave zero with no writeback. An invalid adapter with readable arguments can return zero via diagnostics. With a null argument pointer the diagnostic path itself reads +4 at `141881505`, so a safe stock return is unproved. Use a defensive zero with no dereference for that case. `1419a2334–237d` passes SetRoot's entry count onward without repeating the rounding. Keep the internal architecture-specific PDB storage calculation separate from this WDK in/out query.

### Y01–02 and 198/1a0 · callback guards

- **[D/V]** The new host test target compiled the actual callback bodies on x64 Linux and Windows. Before driver edits, all three initial tests failed on both hosts. A zero-entry request returned 4096. A missing adapter left the input count intact but returned 4096. V2 state 0 left source zero disabled. V1 passed the Boolean control. V3 needs an independent test because the first V2 failure stopped that loop.
- **[A/D]** The 621.01 interrupt wrappers normalize a negative result to C0000002. V3 accepts the all-source sentinel FFFFFFFDh even if the source predicate fails. The normal worker at `14170e160` rejects non-vsync types. The alternate at `14170dfd0` can succeed without action when +3275 is clear. The 2467 mask aliases type numbers modulo 32 and any request can change it. V1 never updates the display. Clearing one source can also clear the aggregate bit while another source is still enabled.
- **[A/D]** Open at `141882dde` can clear just the first device-specific handle and return C0000017 when not ready. Close at `14187b326` can run a device method, then mask a negative result at `14187b39e`. In 2467 two devices given the same numeric input receive the same tag and close performs no work. Check the concrete device +18 and +20 methods before deciding what state should survive an open or close. Keep the caller's handle, allocation object and per-device opening distinct.

### C04–05 / Y08–09 · output ownership on failure

**[A/D/V]** Three more baseline failures in the offline callback target. Each test uses a fresh synthetic adapter with no hardware mapping.

| Test | Stock contract on 621.01 | 2467 callback |
|---|---|---|
| C04 force failure allocating the queue wrapper | `1419093df–3f9` writes the null creation result before returning C000009A. | Same status, incoming handle remains visible. Test core storage exhaustion as a separate failure. |
| C05 pass private data and valid DMA but no queue | `140e3b6eb–71f` checks private pointer, queue, GPU address, then size. All are required before publication. Missing input returns C000000D. | Success and a hardware queue submission counted with no queue. Test each missing input, doorbell and pending events separately. |
| Y08 null queue, 31 bytes | `14188fac5–fb19` rejects the missing +48 queue before measuring available bytes. | C01E0001. The context alone passes validation. |

**Y09 [D]** The queue owns the operational context through +38. The worker caches CPU and GPU fence addresses before dispatch. Submission type 0 calls the paging service and copies back cursor, remaining size and multipass even on failure. Types 1 and 2 share the direct builder. Other types fail. For direct work, page-aligned DMA with private storage starts a 590h-byte record before testing that at least 11 DWORDs remain. A mode selected by the queue and a capability bit then select the emitter. End-on-page padding counts toward the cursor advance, private byte total and decrease in remaining size. No immediate host signal or pending-completion publication was found in that construction path. Separate emitter tests, actual queue execution and fence visibility are required.

### 198 / 1a0 · allocation opening lifetime

**[A/D]** Device creation `1418a33f0 → 141920f00` calls `14191e510`. The store at `14191e54b` sets table `140e9dac0`. Open +18 resolves to `1418d37b0`, close +20 to `1418cc7d0`. The port's tagged numeric value has no equivalent of this lifetime.

1. Translate each per-device KMT handle using `1418c3310`, type 1 and flags zero. Adapter +1980 comes from `1418c34df → 1419b1070`. Its table `140e98030` dispatches +208 and +210 to `140dece80` and `140deddb0`. The WDK interface starts eight bytes into this object. The x64 callback slots are +120 and +128 within the interface. `1418c2050` releases successful acquisitions in order on exit. The 2467 adapter saves only the first a0h bytes of the interface.
2. At `1418d38de–395a`, subresource index must be 0 or 1. Index 1 needs an allocation predicate. Private storage must be present and exactly 24ah bytes. Another consistency check combines two private flags with device +e0. A private pointer alone cannot establish a valid opening.
3. The record at `1418d3ae2–3b8f` retains input handle, backing allocation and owning device. The allocation and device each have a list and a counter. Publication writes the record pointer at item +18. Failure at `1418d4229–429d` closes earlier openings and clears their output handles.
4. With open flag bit 0 set, `1418d5a30` receives the private buffer **plus 10h**. Its bulk copy at `1418d5c71–c94` supplies bytes +ce through +d5 from allocation +1b0. A separate +ce relative write therefore targets payload +de. The 2467 fallback to size or 4 KiB at +ce is ungrounded. Locate the backing fields at creation and preserve unrelated input.
5. `1418cc877` takes 8-byte entries. Incoming device +178 performs conditional accounting. The stored owner handles detach. The cleanup flag gates final destruction. Cover duplicate opens, different owners, deferred free, partial failure and close order.

**[V]** Guest WDK 10.0.28000.0 x64 offset probes compiled for B004h and the current header default. Acquire takes a 12-byte request by pointer and writes an opaque token. Release takes a 16-byte structure by value. The full open structure is 38h bytes and close is 10h. ControlInterrupt3 appears only on the newer of these two profiles. Source presence cannot prove registration.

### C02–05 · separate forms of private data

**[A/D]** In 621.01, validation at interface slot +490 is distinct from submission. Build 2467 reserves that slot. At `140e3f4a0` bit 0 of the **validation** flags delegates to `140e3fb00`. The ordinary path checks context state and a 10h-byte minimum header. The header is a DWORD 4e564441h, WORDs 4 and 1, a zero DWORD and a final DWORD at least 10h. A larger last value still selects payload at +10h. Preparation at or above selector 4502h increments counters before conversion. On success it copies back 590h bytes, sets +53c to one and +540 to the magic. Conversion failure leaves the record uncopied. A safe port needs proven capacity before copy-back.

- `140e38ee0` checks prepared reuse with **virtual** flags bit 7 and a matching address at +38. `140e39290` checks both endpoints for the nonempty span. Zero UMD bytes can select control processing. Ordinary work needs a nonzero size within capacity. Substituting capacity, clamping the length or recognizing only a magic value loses those distinctions.
- `140e3c6a0` has context redirection, prefix and subchannel counting, and independent **payload** flags. A nonzero aggregate needs a 354h source offset and strictly more than eight bytes per entry after the 590h record. `140e3d115` can write a failed context comparison back to payload +0. The port's alternate 30h offset needs independent evidence.
- Queue creation at `14190d130` permits absent private storage. Present storage requires exactly b4h bytes, a different header, counts up to 64 and conditional checks in `14190df30`. Bits 8 and 9 are mutually exclusive. Nonzero counts require bit 9. Bit 10 needs a nonempty list. Bit 11 adds address, capability, engine, size and handle conditions. `14190d2c0` selects mode 1 or 2 from bits 8 or 9, otherwise mode 4 for engine types b–10h or 1dh, else zero. Without storage it selects 1 only for context field +8c equal to one. The queue retains count, flags, selected operands and a nonzero service result. The port retains too little state. Check factory linkage through `141909410`, the service and engine descriptors, and the origin of mode 3 before relying on a mode for a real queue.

### Y01–02 · per-source interrupt state

**[D/V]** Separate failing tests on the offline miniport reproduce the V1 display omission, V2 and V3 state reversal, and aliasing of interrupt 35 to 3. `14000de40` requires an unsigned source below four with a nonzero mapping count. V3 allows FFFFFFFDh separately. V1 and V2 select all sources. In the normal type-3 path the source state at +ab49 and the head reason bitmap at +52f8 are separate. `14170e8d0/14170e510` visit all sources and heads. `14170e610/14170e380` set or clear reason 1 under lock. Verify mapping changes, hardware enablement, alternate mode and delivery separately.

### 098 / 198 · create, open and private-data origin

**[D]** At `1418c7c9d/1418c7e97` the ordinary allocation path validates 58h-stride entries. Private storage must have the 4e564441h signature, WORD +6 equal to one, nonzero DWORD +c, and matching supplied and embedded sizes of 24ah. There is an additional adapter predicate. Build 2467 accepts a much shorter minimum and can continue with defaults. Constructor `1418ca268–2b4` copies 84 bytes from full private data +ba to allocation +19c. Serializer `1418d5c48–c94` performs the reverse copy. Both the port's Create and Open can overwrite +ce with an inferred allocation size. Look for later writers before removing those overrides. The stock serializer separately modifies flags at +de and +10a.

**[D]** The constructor uses bit 50 at +10 to select the QWORD at +116 or DWORD at +112. It also considers a wrapping 32-bit product of +10e and +6a. An override depends on allocation +94 bit 17. Build 2467 prioritizes a nonzero high value and falls back to several other fields. The constructor alone does not establish the final WDDM size or all smaller private-data routes.

### C04 · queue registration and rollback

**[D]** `14190942e` directly calls `14190d130`. Malformed private storage diagnoses C000000D inside the factory. The public result on a null factory return is **C000009A with a cleared handle**. The context slot at queue +dc0 is reserved under synchronization and stored one-based. The manager's nonzero ID at +70 is independent. `140e11660` must succeed and queue +40 must exist. Registration then visits `141907dc0`, `140e10b20` and `140df5b50`. Private fields +40, +48, +4c, +50, +54, +5c, +78, +7c, +84 and +a0 can change before a later failure invokes `140e12a50` and destruction. No restoration of those fields is evident. The port's slot and wrapper omit the manager, registration and private effects.

### C09a / Y01–02 · offline revision checks

**[E/V]** The revised root callback and the 621.01 instruction range above agree for 12,295 trials (12,294 distinct counts). This covers 0 through 4096, six boundary vectors and 8192 values generated as the low 32 bits of i × 9e3779b9h starting at zero. Compared the returned size, entry count, adapter-index sentinel 55aah and adjacent bytes on the emulator. This checks the arithmetic path only. The miniport tests for V1–3 now pass for the normal type-3 software state, source isolation and invalid requests. Windows execution on a GPU remains open.

### 098 / 198 · intervening write found

**[D]** Following beyond the constructor changed the conclusion. At `1418d09e8`, `1418d20e0` computes placement outputs. On the succeeding path `1418d0a00–a29` records the returned size at allocation +68, copies pitch +58 to +1ac, copies +68 to +1b0 and stores size minus one at +1b8. Thus full private +ca, +ce and +d6 are related outputs on this path. Do **not** merely preserve the input bytes. The same +68 supplies the full WDDM size. The separate serialized +112/+116 uses the low 32 bits of +60. Trace the branches that bypass this placement and downstream writes.

**[D]** `1418d5260` clears the 58h-byte descriptor and publishes the allocation pointer at +38. +48 points to allocation +120 and +50 uses allocation +1f0 (initial default 78100000h). Build 2467 uses a fixed 78000000h and leaves the hint without an equivalent owner. Bits 26,21,27,16,28,29,30,22,23 of object +e8 and bits 59,10 of +d8 map to output flag bits 0,2,3,4,7,8,9,15,16 and 14,17 respectively before provider and capability overrides. The subresource predicate `1400a61e0` is allocation +d8 bit 51. The device condition `1400a97f0` reads +c0.

### C04 · queue manager and cleanup

**[D]** The final manager table at 140e9dfd0 selects `14193e400` and `14193e850`. Candidate generation happens before locking. A collision in the ordered DWORD list unlocks and retries. The queue requires a nonzero ID. Membership in the context and adapter is independent, with separate link fields +18 and +28, separate locks and count changes only on insertion. `140e12a50` can perform flagged cleanup even if the underlying object is absent. The deleting destructor calls `14190c700` before releasing storage. The port cannot model all of these obligations with one slot index.

### First offline milestone · 2026-12-17 UTC

**[V]** On 60999a7, the first 11 callback tests reproduced failures on both Linux and Windows. Splitting the three interrupt entry points and adding malformed-array cases brings the suite to 15 tests. [Callback contracts](tests/miniport/contracts.rs) exercise the actual kernel source without its entry point. Host pool, timing and spinlock primitives are test-only. Step 4 of [validation](tools/validate_all.ps1) now runs this target as well. The Windows run passed all six gates, 8 ABI, 115 core, 15 miniport and 7 PE self-tests. The callback checker matched 101 assignments. Largest measured kernel stack frame was 824 bytes.

| Scope | Revised contract under test | Still open |
|---|---|---|
| C09a | Root byte count and entry-count writeback, including zero, 4 GiB round-up and wrap | Real VidMm call, binding and lifetime |
| C01 / C02 / C04 / C05 / Y08 | Missing legacy inputs skip work with zero, virtual missing private storage returns C00000BB before reservations, failed queue construction clears output, incomplete queue submissions and null-queue signals fail before publication | Actual registration, packet conversion, submission and fence delivery. Wrong-adapter rejection is a defensive check. |
| Y01–02 | V1 Boolean, V2/V3 zero enables, normal type-3 broadcast, per-source fan-out, invalid-source check, preservation of other reasons and aggregate enablement | Live topology, routing predicate, hardware registration, IRQ and vblank |
| Y11–15 | Null-adapter query outputs preserved. Preempt and timeout wrappers can return zero without dispatch. Reset rejects missing inputs. | Real progress, reset and recovery. The tests neither execute work nor advance any fence. |
| 198 | WDK x64 tail, missing list, unsupported index and missing or wrong-size private storage. Preflight protects against publishing a partial array. Flag bit 0 gates serialization. | Translation, valid openings, precise per-item failure order, rollback, private-data provenance and close. |

All results here are offline. The VM still runs 2467. These checks do not establish valid-path parity or approve a hardware switch.

### 098 / C04 · placement modes and destructor order

**[D]** Every successful return examined from `1418d00a0` passes the +1b0 size update. Later checks may still reject the allocation. Placement uses the requested layout and the service at `1419631f0`, conditional padding and alignment, and a further transform at `1418cc030`. Mode selection can promote ordinary 4 KiB rounding to device granularity or 2 MiB. Pitch may be rounded to 512 before a narrow product. These transformations distinguish the requested, layout and placement sizes. The unconditional 4 KiB default in 2467 misses the dependencies. Track case selection through the calls before implementing the placement engine.

**[D]** Queue teardown `14190c700` releases the nonzero manager ID via +20, conditionally visits the collection at +4310, calls `140e10c90` then `140df6840` and finally destroys the base. Underlying cleanup in `14190d600` and auxiliary unregistration in `140e12670` are separate. `140e111b0` may set up a 1000h-byte area with capacity 255 and a 40h registration. Class 1dh has an explicit entry on setup but requires further checking in cleanup. The actual manager uses a four-byte candidate supplied by `14193dff0`. Check slot return, both unlink helpers and provider before implementing queue teardown.

### 2468 control · stock boot 20261216-184613 guest time

**[VM/O]** On 621.01 the KMT private vs Rust first-difference test stopped on its first query with 4,578 differing bytes in 320 runs starting at +a8. This is the same count as the previous stock vs model test. The **403** ranges are the different cross-driver measurement. All 16 fresh 8 MiB heaps were zero and write/read matched. Direct and separate compute each passed 16 frames at RGBA8 and RGBA16F (65,536 pixels per case, digests d0919dc5 / d4ac9dc5). The 4,096-pixel direct/copy readback digest was e24025c5. No display or watchdog incidents were found.

**W02 [VM/O/D]** Stock reports GSP firmware version N/A. No matching R620 queue pair was observable with the existing boot-ABI probe. This is missing coverage. It does not establish zero traffic or that the port's path applies to stock. The KMD contains R620 code. Compare activation, routing and the observable WDDM path before assuming identical firmware traffic. Independently, both Rust unpackers check against backing storage, so an inner message can exceed its declared envelope but still fit page padding. The kernel and core also treat malformed, stale and incomplete queue entries differently. Check the stock receive and cursor paths before changing either.

### W02 / W04 · receive cleanup and placement dispatch

**[D]** `140647c60` separates three ordinary attempts from 16 additional skips of stale elements. The first empty lookup yields 10006h without consumption. Invalid outer length (3ah) retains a one-element count. Partial publication (55h) uses the whole calculated count. Invalid version, vendor or magic yields 25h. The fresh case marks the first shared element SEEN and fences before processing. Failed final consumption overrides the status with ffffh. `14095bed0` and `14095c1a0` publish wrapping 32-bit counters. Only the element address uses modulo. The independent core transport reduces the counter modulo capacity. The miniport waits longer on partial entries and has different failure and consumption order. Verify boundaries and repeated reads independently.

**[D]** `1419631f0 → 140e34d00 → 141962d40` selects `1400e9cc0` for action 12h. Descriptor +14 is decisive. The later `1418d1620` can choose independent read and write masks, remove a provider segment, override both from a capability, or reject insufficient capacity. Eviction defaults to the context field +20 with a conditional segment override. Action 13h in `1418cabb0` has separate bypass and failure behavior. The port's placement policy needs comparison against actual adapter-allocation events before changing the masks.

### W04 / W02 · service routing and ring arithmetic

**[D]** The eleven records at `140eaf0b0` map actions 12h and 13h to `14015d110` and `14015d260`. Action 12h uses RM control **20801342h** with 38h bytes, acquiring a temporary 2080h object when required. Class and existing-handle lookups use d02h and 800293h. It copies results back even on control failure and releases a temporary object. Action 13h allocates class b1h with 78h bytes. The port's allocation policy lacks the corresponding control, object and failure lifecycle. `1418cfbd0` orders preferred placement from +77 first, then the remaining intersection of +75/+76. `1418cf3f0` also checks the actual read and write intersection. Resolve the provider behind adapter +1e8 separately from the allocation table.

**[D]** Cursor refresh on 621.01 reads the peer at lookup index ≥ cached budget and at advance count > budget. A full ring is valid. Both zero and ffffffffh are ordinary observations for valid unsigned distance. Invalid distance retains the previous peer except that raw zero with previous full occupancy substitutes the local counter. Read and write register paths `1401706a0/140170780` include mapped-access helpers. Verify publication ordering, barriers and runtime selection individually.

### Stock-only ETW attribution check · 621.01

**[VM/O]** Process-only collection missed 135 of 141 allocation ends in a direct/copy trial. Pairing by a live global allocation object recovered all 141. In event 422, five of 13 starts had no queue handle. The parent queue field matched all 13 event 423 ends and also appeared as the context for queue submissions. Six regular and three single-object synchronization packets matched nine queue ends, with six hardware submissions and six progress events. Zero provider losses were reported. One additional context stop had no observed start. Preserve that attribution gap. Matching parent pointers within a single run does not establish identity across installations.

### W04 / C04 · concrete provider and unlink checks

**[D]** Adapter +1e8 reads the pointer at +67e0. At `1418b4a26–4a62` the factory `1419b3030` selects the extended provider 140e98500 for type 1 or 4 and 140e98790 otherwise. The allocation table is a different object even when it shares a getter. Extended provider +b0/+b8/+c0/+c8/+d0/+d8 read fields +5ac/+5b0/+5a8/+5b4/+5bc/+5b8. All six initialize to fh. Placement with input bit 0 can use **two** segment IDs. Trace initialization before mapping any ID to a public ordinal.

**[D]** PE import resolution at 140e5d050 confirms that the manager provider requests four bytes through BCryptGenRandom. Manager lock imports at 140e5d550/558 are the guarded mutex pair. Context and adapter unlink helpers `140e10c90` and `140df6840` decrement +310 and +67c0 only for linked records. Neither touches the context slot bitmap at +318. Establish its separate release.

### Stock loopback · real-time DxgKrnl events

**[VM/O/V]** Two more stock direct/copy trials using the [in-memory event comparison](tools/compare_dxgkrnl.md) matched every selected histogram bucket. Dispatch-thread attribution varied. Both trials had the same extra context stop and zero observed outstanding keys at stop. Event 422 includes eight starts with handles and five without. The observer accounts for 244 and 245 as independent packet-start forms. Six offline synthetic tests cover pairing across threads, missing child handles, foreign activity, multiplicity, incomplete records and both synchronization forms.

### Signed 2468 · boot 20261216-190136 guest time

**[VM/O]** Same passed-through RTX 5090 and 1920×1080 MTT path. Driver source [8e8f5ca](https://github.com/nvdriver/nvdriver-windows/commit/8e8f5ca53b7b6fd5daa81f46bea55146aa44d88a), INF d71ebee, observer 3093b9e, stock and candidate SYS identities as recorded in [HANDOFF.md](HANDOFF.md). The guest restarted normally after each bind. The custom driver passed the same 16 × 8 MiB default heap controls, four 16-frame compute/draw cases and direct/copy test with the stock digests above. No new display or watchdog incidents observed. Ten remaining SetRoot records showed 512 entries each. No sizing callback remained in that log sample. This supports binding on the normal path. Only the offline tests exercised the boundary values.

- **A01–02.** Fixed input, 52,728 bytes. 4,669 differing bytes in 402 runs. The whole difference in byte membership from the original 403 runs is offsets aa, ac, ad and ae. The sampled memory clock happened to match. Eleven of twelve clock words still differed. This is **no evidence of a fix**. Both repeat comparisons changed two PID bytes (+7c6f/70). Both cross-driver identity predicates passed. The two engine control replies, compact masks, segment count and two aperture limits matched, including a common access denial with zero property payloads. The six live 2468 adapter queries agreed with the Rust model.
- **W02.** In the 2468 direct/copy control, the in-memory R620 observer paired 73 requests and 73 replies, checked ten allocation roles, saw no cursor delta and emitted no difference against the REA role model. It had no live stock ring to compare. Nineteen replies were encountered first during polling.
- **S01/S06/C04/Y08.** Two repeats per installation matched on all selected DxgKrnl histogram keys within that installation. Cross-driver comparison found 159 differing buckets, counting starts and ends separately. Six queue starts agreed on the selected fields. Stock used 13 parent hardware queues (eight with handles), six submissions with matching progress and three single-object synchronization starts. The port exposed six DMA starts and ends, no hardware queue and no single-object synchronization start in this trace. Seven vs eight matched context lifetimes. Both had one further stop without an identified start. The differing context rows reported DMA bytes / segment / private bytes of **12288 / 1 / 4496** on stock vs **0 / 0 / 16384** on the port. Recover the route and context type before changing sizes. Raw node numbers do not establish equivalent engines.
- **W04.** Stock had 141 matched allocation lifetimes vs 127. Stock alignment counts were 129 × 4 KiB, 9 × 64 KiB, 3 × 2 MiB. The port had 125 × 4 KiB and 2 × 64 KiB. Stock reported packed preference 01001002h on 29 starts and 02002001h on one. The port reported only scalar 1 or 2. Allocation start priority 78100000h appeared 77 vs 75 times. Both also have three other observed priorities despite the fixed KMD assignment in the port. ETW is a view after Windows processing. Its field named dwReadSegment is zero on both, and offset +28 in the WDK allocation entry is a union with MmuSet. No direct KMD field inference from this alone. Different scheduler modes affect allocation populations. Pair by allocation origin for further attribution.

### W02 · wrapping counters and allocation of queue slots

**[D]** In the 621.01 R620 helper family (TX lookup/publish 14095c110/14095c1a0, RX lookup/consume 14095bca0/14095bed0), capacity is fully usable. Only a slot address uses a remainder. Publication advances a wrapping 32-bit counter. Both ends cache a peer cursor and a budget. Lookup at or beyond the budget, or advance exceeding it, samples the peer once. An impossible distance preserves the cached peer, except that a zero sample with the previous occupancy exactly full substitutes the local cursor. FFFFFFFFh can be a valid sample. The port reserves one slot, folds published cursors, and can treat a bad read as an empty queue. Three copies of the arithmetic differ from stock, in the miniport GspSession, core RingIndices and currently unreferenced QueueRing. Check the host observer and fake peer for the same mistake. Pending offline differential tests. Shared ring availability on live stock is still unproven.

**[D]** The fake boot peer in gsp_transport and mock RM peer in rmapi also reduce the published tail modulo capacity. Both can agree with an incorrect host until a full turn of the queue. The live miniport already uses wrapping local indices for DMA addresses. Its discrepancy concerns space checks, peer validation and publication timing. Queue initialization at 14095c056 sets the TX budget to the descriptor count. RX attach at 14095bd50 checks the descriptor (including version, stride, capacity and data offset) and depends on successful TX initialization. Audit the miniport's own attach separately.

**[D]** A fourth implementation in gsp_live::GspLiveQueue reserves a slot, probes 110c04h even on TX cache hits, rejects all-ones unconditionally and normalizes both counters. Only its unit test currently uses this path. It correctly addresses the command peer at 110c04h even though the other module names a different register (110c80h) QUEUE_TAIL_0. Consolidate with the shared cursor contract and keep the command and message register identities distinct.

### S01 / S06 · separating scheduler effects from the context contract

**[D]** On both paths, segment set comes from adapter +d03c and the private allocation is 1190h if the DWORD at 1413f3ac8 is at least 4502h, else 1198h (14190a22a–a25e, 140e0f2e9–f31d, f3aa, f501–f530). The port uses 4000h and can return an empty segment set. The observed 3000h DMA size is unconditional only on the HW path. SW negotiates through 140e10450, sometimes overrides the triple with 3000/20/20 or 3000/80/a5 and can finally clear both list sizes. Resolve sources and establish compatible private storage consumers before reducing sizes. HW ORs 3 into caps. SW still needs a complete caps trace.

- The 14187d360 DDI reports C0000017h for missing device/arguments, clears the handle on failed operational admission and preserves C01E0009h while normalizing most errors to C0000017h. The port uses C000000Dh on null and passes through other errors. Device dispatch 140e0eb50 checks node, affinity selection and request bit 4 against adapter +1c0 bit 54 and node +4 bits 19/25. Zero affinity falls through the bit scan. Trace index bounds and diagnostics before mapping to a default. HW and SW do separate private-data processing, including identifier deduplication. No proof yet for the port's synthetic output near +d70.
- DestroyContext 14187e960 returns success for a null handle and normalizes negative delegated results. The port rejects null. The worker 140e0fda0 protects lifetime through a guard, conditionally removes two manager registrations in separate critical sections, processes pending delay and branches on context +70. Ordinary cleanup covers capability-dependent processing, counters and 140e101e0. The exceptional branch uses virtual +18. Manager removal in 1418f75c0 and queue unlink in 140e10c90 do not establish release of the separate context +318 queue slot. Track rollback as well as final destruction.

### W02 · frame handling and caller dispatch

**[D]** Constructor 140648345–385 selects a 18h or 28h minimum, 1000h stride and 10000h maximum. TX 140647f90 looks up and copies each full page with a fresh 1,000,000-unit timer. A missed deadline increments +68, affects logging on subsequent waits and returns status 3 without publication. Each obtained page clears the counter. One publish at the end, mapping a failed advance to 40h. Port waits up to two seconds for the whole batch, fills just the final suffix with zero and has no prior-failure state. Verify the pause and timer mode separately. R620 attach in 140648760 uses a separate timer with liveness checks.

**[D]** Receive 140647c60 gathers full pages up to three times. Empty first lookup gives 10006h with no consume. Bad outer length gives 3ah and a one-page consume, invalid transport fields give 25h. Failed later lookup gives 55h, attempts the entire count on cleanup, failed consume overrides with ffffh. Sixteen stale skips consume separately. A seventeenth terminates through cleanup. Only a validated fresh message is newly marked SEEN, before publication. This precedes inner dispatch. Current miniport and safe transport handle all four cases differently. Neither the outer worker nor the classifier proves strict inner-length equality. Bound safe slices to the declared body and treat logical continuation separately.

**[D]** Classifier 1401b2670 matches RPC by both function and sequence. GMCAPI requires nonzero expected function, a low-24-bit match and a zero-extended matching sequence. Unmatched events dispatch separately. Unknown subtype falls through. Boot caller 1401b9bc1 selects e9h / sequence zero / mode two. Review the port's event waits, history and fragmented replies against these paths.

**[O]** Offline x64 emulation of the four exact cursor routines exercised 81,526 synthetic operations (51,513 reads, 20,212 writes). A further 2,580 plaintext receiver runs used synthetic DMA pages, scripted register access, a bounded page-copy substitute and diagnostic sink. All nine initial regression tests failed on the 2468 source before changes. No GPU access or claim of active stock traffic.

**[D]** The PE import at 140e5d4a0 is RtlGetVersion. 1461e56e3 supplies a 11ch-byte structure at 1413f3abc, putting dwBuildNumber at 1413f3ac8. Resolve the WDK layout and teardown use before wiring this through. Mask initialization at 14193b8c9 calls 1419389c0 with selector 2, then checks provider +c8 and conditionally removes a segment bit. In the separate TX path, 1400fde30 jumps to 1401c7672, which has twenty PAUSE operations before returning.

**[D]** Both provider exclusions matter. With stable fields M(id) is zero for IDs 0 or fh, otherwise the bit at id−1. Selector 2 combines M(B0) and M(C8), then 14193b8ef–b9e9 removes C8 and B8. The initializer requires both a surviving mask and a nonzero raw B0. On the extended provider, B0/C8/B8 read +5ac/+5b4/+5b0. Do not import allocation-specific exceptions into the context segment set. Track source ID population and alias cases.

**[D]** SW negotiation 140e10450 rules out a zero DMA size on success. Context mode +68 is distinct from +8c type. Mode 3 or mode 2/4 without the subordinate uses 3000/100/1c8. Otherwise missing prerequisite objects fail. Subordinate +48 bit 2 selects 3000h, otherwise bit 0 selects c000h, else 20000h. Per-list ceilings are 400/800, 100/1c8 or 80/a5 depending on +c2d bit 0 and signed +67a8 thresholds 30/60 decimal. Zero or excessive requests become the ceilings. Smaller positive requests survive. Confirm final overrides, private header guards and list clearing by vtable. SW factory 141903440 checks an exact df5h private form and its flags, node and selector relationships, beyond the port's ad hoc field checks.

### W04 / S06 · actual provider order and SW overrides

**[D]** Extended provider insertion in 1419b3da0 is one-based. It considers a coherent aperture (C0), additional local ranges, system-populated segment (C8), secondary and primary local memory (D8/D0), ordinary aperture (B0) and an additional aperture (B8) in that order. +228 flags 4 and 8 can alias B0 to C0 or C0 to B0 respectively without an insertion. Totals count actual descriptors once. Primary local visibility uses bit 4000h with 2 MiB truncation. C8 has separate visibility tests. No fixed one-to-one correspondence between a public ordinal and a getter follows from a segment count. The three-segment observation and surviving B0 ID 1 suggest testing the C0→B0 alias against live IDs and capacities.

**[D]** SW vtable 140e9f748 +38 reads context +84 and +68 reads +30d. A nonzero +84 plus the type predicate selects the 3000/20/20 override. Both creation paths can subsequently zero the lists for node +6 bit 0 and nonzero +30d. Type assignment is single-use, so the attempt to set 9 after 0 cannot replace it. The private selectors accepted by 140e10a10 are 2–8 and 10 decimal. +df1 has three nibbles limited to 0–2 and upper bits clear. v150 and v168 perform subordinate initialization and role-specific checks, including repeated private IDs and flag bits 23–24. Follow the vtable paths and capability sources before enabling new types.

**[O]** All four new miniport DMA regressions failed with the prior session implementation. The final command slot timed out, a stale page prevented delivery of the following reply, malformed transport was marked fresh, and invalid inner RPC data left the tail unchanged. Test memory backs both the BAR and coherent pages. The independently compiled core now has zero differences against the 81,526 cursor and 2,580 plaintext envelope cases. The latter compares status, position, cached peer, budget, register and copy counts, count of marked slots and subtype output. These tests use no physical hardware.

**[O]** The independent host observer also rejected occupancy equal to capacity, applied remainder before 32-bit wrap on later pages, and used a reduced slot number for reparsing. These checks could drop valid batches. Existing 2468 samples had no reported cursor gap. Add separate RX-descriptor coverage, complete wrapping arithmetic and an explicit overrun condition for distances above capacity. The port previously used fixed offsets before validating the device-provided response descriptor.

**[D]** The SW constructor at 1419033b3–33c8 sets +30d from request flags bit 2, independently of +30c. Caps writer 140e0e960 sets bit 0, then uses private +14 bit 14 and 141927aa0 for bit 1 while preserving the remaining bits. Type, node and null guards precede these writes. In the 51h-byte block at +d70, 1418d9f30 writes subordinate values and capability bits, a conditional device lookup, FFFFFFFFh at relative +40 and a role-specific QWORD. Relative +28–3b is untouched by that writer. The port's hardcoded handle, 10000h and 4000h do not implement it. Control modes 1–4 also have owner links and separate subordinate slots in 141983010.

**[D]** Two aperture descriptors plus a single primary local descriptor, assuming no export filtering and stable provider values, are consistent with C0=B0, D0, B8 in that order. C8 does not have the aperture flag. 1419b6b20 applies a 64 MiB minimum, handles input overrides and merges aperture capacities under flags 4/8. The existing live comparator sorts limits, losing order. Preserve a separate comparison of indexed segment roles.

### W02 · R620 queue implementation and offline gate

**[O/V]** Shared cursor, per-page TX and plaintext RX code now serve the miniport and fake-device transport. Cursor tests include valid FFFFFFFFh, full capacity, reset observations and 32-bit rollover with non-power-of-two capacity. The four miniport failures now pass. A further 1,356 offline comparisons to 140647f90 had no differences (1,204 successes, 152 timeouts). Checked six header words, sequence of timer starts and flags, peer reads, timer checks, retry pauses, page destinations, publications, final counters, prior-failure count and status. Time was scripted. No claim about wall time or live firmware acceptance. The host observer separately passed 30 occupancy and wrap cases. The Windows trial gate passed 6/6 with largest frame 824 bytes before adding three more core regressions.

The port initializes unused TX padding to zero to avoid disclosing stale scratch data. The comparison covers the protocol bytes and published page count. It does not establish what stock leaves in unused bytes. Encrypted sessions, RX descriptor attachment, boot gating, active stock queue backing, event routing, DMA lifetimes during reset and end-to-end R620 equivalence remain open.

**[V/D]** x64 WDK compile checks at interface b004h and the current installed headers confirm RTL_OSVERSIONINFOEXW size 11ch and build field +c. CreateContext size 48h, ContextInfo +24h, Caps +3ch. In QUERYSTATISTICS the x64 segment result fields CommitLimit, Aperture and SegmentProperties begin at decimal 24, 64 and 128 from the entire argument. SegmentType 0, 1 and 2 distinguish aperture, memory and system memory. Compare both Aperture and SegmentType. KMT can expose additional segments beyond the two descriptors emitted by the port. In 1419b577d–5785 the extended provider explicitly clears flag 4 and sets flag 8 before aperture normalization. This supports the C0→B0 alias, conditional on the following code preserving those flags.

### W04 / S06 · indexed QueryStatistics, stock 20261216-193218 vs 2468

**[VM/O]** The two aperture limits matched as an unordered pair, but the first two segments are reversed. Eleven differences among eight selected properties for each of three KMT indices. Index 0 on 621.01 is a system aperture, group 1, 17,109,008,384 bytes, preserved during standby. Index 0 on 2468 is local memory, group 0, 32,212,254,720 bytes and lacks that standby bit. Index 1 on stock is local memory, group 0, **33,750,515,712 bytes**, vs group 1 system aperture on 2468, 17,109,008,384 bytes. Index 2 has segment type 2 in both cases. The API counts that system memory entry as an aperture too. This corrects the earlier three-provider-descriptor hypothesis. Do not infer a third hardware aperture from this count. Check KMD/OS indexing, the memory reservation, flag translation and **every** consumer of a segment ID before changing order. The role-aligned local capacity gap is 1,538,260,992 bytes.

**[VM/O]** The 2468 observer recheck matched the RX and TX V2 descriptor geometry at 63 slots and 4096-byte stride. The direct/copy trial paired 73 commands and 73 responses with no observed gap. This checks the initialized layout, not the startup visibility timing.

**[D]** The hardcoded role mapping reaches QuerySegment4 descriptors and paging buffer mask, the WDDM logical allocation and placement policy, context DMA segment set, SetRootPageTable, and both aperture and cache selection in UpdatePageTable. QuerySegmentCount separately returns 3 and QuerySegment5 clears its output. Verify those two dispatches independently. WDDM SegmentId zero for implicit system pages is separate from both a public KMT index and the hardware GMMU aperture field. Preserve all three namespaces when changing roles.

### S01 / W04 · 621.01 software scheduling, boot 20261216-193401

**[VM/O]** Same guest and KMD with scheduling disabled in dxdiag and no hardware queue submissions in the direct/copy trace. The differing context rows still have 3000h DMA bytes, segment mask 1 and 1190h private bytes, zero list sizes and affinity 1, including nodes 0, 4, 5 and 12. Scheduling mode cannot explain the 2468 sizing discrepancy. Eight contexts, 124 allocations and six type-zero DMA starts in both software scheduler runs. Both had extra ends without identified starts. Repeats differed by one type-5 queue end. Keep this attribution gap separate from KMD behavior. The default-to-software comparison had 38 differing histogram buckets. Segment roles were unchanged. The software boot's local commit limit was 33,749,467,136 bytes, exactly 1 MiB less than the preceding default boot. A single change across a restart cannot establish a scheduler effect. No performance runs with the override.

**[D]** The legacy QuerySegmentCount comment attributing a fixed 3 to 141952da9 is incorrect. That instruction stores a virtual result, with preceding output and global gates. QuerySegment4 at 141955b9a also dispatches +160h, and obtains the paging segment from +d044 (B0) independently of the context +d03c mask. Determine the actual table and switch selectors.

**[VM/O]** Restored the original absent scheduling override. Stock boot 20261216-193513 reported hardware scheduling enabled again. All 24 selected indexed fields returned to their initial values, including the local commit limit. Three ETW buckets differed from the initial default, all ends (DMA type 1 and queue types 5/8). These additional events lack corresponding observed starts. Separate unmatched from confirmed lifetimes before interpreting cross-boot deltas.

**[D]** The switch table at 141952fd4 maps types 43 and 44 to 141952d6b and 141952db4. Adapter slot +160 resolves through 1418b2640 to provider +98. In the extended provider 140021090 reads +230, the descriptor count. QuerySegment4 requests RM 2080133ch with 108h bytes before delegating to provider +218 with either data or null. The port omits this conditional path. Context base 1419044f0 initializes +84 to zero then selects the first in-range set bit. The earlier admission index scan remains separate.

### S01 / W04 · Context admission and segment exporters

**[A/D]** Guest REA verified 621.01 image identity, ranges and provider dispatch. At 14187d360 null arguments leave the handle untouched and return c0000017h. Failed outer admission clears it. Invalid node, affinity selection or scheduler-mode pairing in 140e0eb50 rejects before handle publication. Constructor/late rejection clears it. The wrapper preserves nonnegative statuses, c0000017h and c01e0009h and maps other errors to c0000017h. At 140e0e960 caps depend on context kind, node flags and private data. 141927aa0 latches device +134 on first request, rejects a conflicting request without replacing the latch, and the caller still publishes the inverted request in +30c and Caps bit 1. The port lacks these transitions. D90 derives from per-member 801802h requests at 141925f70, DAC from subordinate +22c with a conditional 180h clamp. Trace the SW caller and actual subordinate values before replacing private output.

**[A/D]** 1419b5bd0 walks IDs 1 through count using the caller's stride, preserving unrelated destination flag bits. The current zeroed descriptors lose these and conditional fields. Source bits 0–9 transfer directly, 11–14 shift down one, 16 copies and 17/18 swap. Follow the build threshold and capability bits separately. +248 is an independent commit limit. RM result 2080133ch counts covered entries for non-apertures only, 1–63 entries or zero. 141952d6b checks global 1413f432a and output before writing only the low 16 bits of provider count. 141952db4 invokes Segment4 then repacks fields, excluding the prior commit limit and writing 9 at +54. Reconcile the 58h source stride with reads at +58/+5c against the WDK contract. Both KMT samples have a third system-memory row. The provider's extra B8 role depends on +668 and cannot be inferred from that row.

**[V]** Observer regression tests against 6cceacf reproduced four failures. An unpaired end entered the histogram, a mismatched stop consumed the pending packet, progress after teardown was lost, and an older histogram could be compared without declaring its counting rules. Schema 2 retains diagnostic counts and uses matched completions. All ten synthetic cases pass locally. Historical counts remain tied to the original observer. No KMD behavior changes in this step.

### Signed 2469 · boot 20261216-194232 guest time

**[VM/O]** Same passed-through RTX 5090, 1920×1080 MTT, audio stopped, restored stock 621.01 boot 20261216-193513 versus 2469. Installed image SHA-256 C2C646CDED716FBF35B5FD73FD53A1DB2EF87F6D34FBE09D5AA2EC137A844F55, source 140a780, observer 37c0a90. No new guest health alerts. Both sides passed all 33,554,432 fresh heap words, four 16-frame draw/compute tests including async and FP16, and 4096 direct/copy pixels (digest e24025c5). The CPU private-query model matched six candidate queries, while the first full stock query differed.

- The cross-driver NVDX mismatch set remains byte-for-byte the same as 2468, 4,669 offsets in 402 runs. Repeat queries on either driver varied at 7c6f–7c70h. PID/LUID relationships and compact mask comparisons agreed, including a matching denial with no payload. Sorted aperture limits agree, while the indexed order, standby flag and local limit still differ.
- Two schema 2 observations per boot, zero differing buckets within each pair. Cross-boot 159 differing buckets, 71 each for allocation starts and ends, seven for context starts. Stock 141 allocations, seven contexts, 13 hardware queues and six HW submissions/progress pairs. Port 127 allocations, eight contexts, six DMA starts and matching ends. No outstanding tracked keys. The first stock repeat had 47 DMA and 103 queue ends lacking starts, the second zero of each. Each stock run also included a context end lacking a start. These are unresolved coverage gaps.
- R620 receiver descriptor matched 63 slots. First bounded observation paired 113 of 113 TX/RX against the REA-derived GR role/order and success checks. 22 checked allocations and zero cursor gaps. Distinct from the 73 pairs observed in an earlier window. Total traffic includes other guest activity. No stock shared-queue transcript is available, so this cannot establish equality of command contents or count.

**[VM]** Second bounded 2469 observation with the same direct/copy test paired 73/73, ten checked allocations and zero cursor gaps. Both runs matched the pixel digest. The repeat demonstrates variation in the captured workload window on one build. It cannot assign the first run's extra 40 exchanges to a driver change.

### W04 / S01 · Verified provider inputs and version bounds

**[A/D]** 140e0e350 selects existing adapter subordinates or 140e0e6e0 according to the per-context flags, descriptor and kind. Fresh ordinary construction through 1418a73f0, 1418da1d0, 1419808c0, 1418d9a30 clears the flag qword and sets bit 2 while clearing bit 0 for the +234 bit 3 path. 141983820 independently establishes that same pair. These inputs select a DMA ceiling of 3000h in 140e10450. Existing subordinates, subsequent mutations, and the exact node table still matter. Context private +24, +28, +2c can request smaller sizes.

**[D]** Guest WDK 10.0.28000.0 DXGK_SEGMENTDESCRIPTOR5 includes CommitLimit and appends SegmentType and SlabSize, unlike the 58h in-place layout at 141952db4. Resolve the interface/version distinction before using either layout. Segment4's named AperturePreservedDuringStandby extension also differs from the original PreservedDuringStandby bit. Check how the OS reports each. The current blanket clearing of the Segment5 outer buffer destroys its embedded pointer.

**[A/D]** 1419389c0 with B0=C0=1 and D0=2 maps private input bit 0 to WDDM mask 2 and any of 6ah to mask 1. 1418d16b6 transforms A+75 and +76 independently. 1418cfbd0 emits +77 first, advances a nonzero cursor to at least 2 and then visits remaining common private bits. 1418cfcca duplicates the last filled slot into slot 4 for final cursors 2–4. This accounts for stock preferred values 01001002h (29 allocations) and 02002001h (one), which the port's scalar preference cannot represent. All 141 observed stock read values were zero and evictions one. These are post-OS observations. Verify the KMD writer and filters independently.

**[A/D]** 1418c7f16 passes private +10h through 1418cd3cc to 1418ca060. This confirms separate private +72/+76/+7a read, write and preferred selectors. 1418d12a0 intersects write with read *before* replacing private bit 3, then defaults and applies policy. Preferred emission does not deduplicate aliased B0 and C0. 1418d52bd serializes A+78/+79 separately. 14193ba20 derives adapter +d040 from provider B0. 1418cdca6 writes that mask to +20 of the factory scratch object, which 1418d1921 uses for eviction. This explains the divergence on allocations without a fallback. 1419033ba stores Flags bit 2 in context +30d, which 1400a8040 returns. That predicate and the node descriptor's bit 16 gate the final list clear, leaving DMA intact.

**[V]** Prior to the role change the same five new callback tests failed on Linux and Windows. The count included an extra row, header changed a zero stride, descriptor order and standby flags differed, caller-owned fields were cleared, and a segment-1 PTE used the local cached aperture. 19 existing cases remained green. Added a test-only current-process binding and excluded the variadic debugger print from the user-mode callback test.

**[D]** Another allocation lifetime gap is visible in WddmState::create_allocation. A full 8192-entry array skips registration but returns success and increments the handle. The live wrapper has independent pool storage, while destroy attempts array removal and ignores a missing entry. 1418cd310 constructs an individually allocated object before publication. Trace resources and per-device openings before replacing this duplicate bookkeeping. A new fixed admission limit would change the live behavior on large allocations.

**[A/D]** Guest REA confirmed the B0 eviction source. At 1418cfe7e the initializer loads the factory scratch argument, then passes it to 1418d00a0 at 1418cfea0. 1418d0c8b dispatches 1418d1620. Capacity admits equality, rejects an empty union/no fitting segment. 1418d62d9 checks the **full dwords** before truncating. The preferred selector is nonzero and one-hot here. Internal normalization defaults are reachable only after earlier gates. 1418d5291 clears the full 58h output entry and later stores a usage hint at +48. The port preserves some stale inputs. The port's standard generator writes both size representations even though 1418d6476 checks the selector and rejects conflicts. Check the producer before enforcing size checks.

**[A/D]** In the remaining fresh-context initialization paths 14197f99d changes bit 6 of S+48, while 140e306a1 writes the embedded cursor at S+288. Neither changes the ordinary DMA sizing bits. 141982640, 141983e60 and 141982b90 own additional backing records and conditional shared references that are missing from the port. Transitive initialization, ownership and cleanup remain open.

**[A/D]** 141952fd4 routes type 4 to c000000dh. Types 2 and 5 have no stride and dispatch distinct descriptor layouts. The caller count survives the second pass in types 2/5/11. 1461e3cdc and 1461e3cea bind WDDMv2vEnablePBMM to 1413f432a, tested by types 42, 43 and 45. Registration width one is unrelated to its default. The matching PE places RVA 13f432ah in the zero-initialized .data tail, beyond raw end 1395a00h and within virtual end 140db08h. No named override was found in 333 accessible guest keys under the NVIDIA service, video, display class and global branches during 2469. This establishes the image initial value, not a live memory sample. Type 44 has no equivalent direct gate. Revise the synthetic type 43 expectation for the disabled profile.

**[A/D]** 1418c8dd0 builds ordinary standard allocations with distinct selectors, usage, size encoding and source ID. On a single adapter +92 remains zero. Cross-adapter GDI 7 uses a 32-bit pitch product without the port's minimum. Type 5 uses only a 64-bit size and attribute 50. 1418d6130 rejects conflicting nonzero extended and regular sizes. 1418f13e0 can rewrite format/size before validation. Additional source-ID, usage/capability, size and +146 mutation conditions remain to be ported. Priority is initialized by 1418ca2ba from private +8a, default 78100000h, and published from A+1f0. The port used a fixed 78000000h.

**[V/E]** Ten red Linux and Windows callback tests before the fixes including malformed private descriptors and capacity. On a synthetic single-member provider, 42,224 comparisons of selector normalization, mask conversion and preferred packing against the 621.01 instructions matched the new Rust helpers. The fixtures supply V158=1, selected adapter properties, two active IDs and optional explicit masks. They stub diagnostics. Some cases deliberately exercise internal states that would fail public admission. This does not test adapter admission, storage ownership or dynamic provider properties.

**[A/D]** Legacy V200 at 1419b5ea0 traverses IDs in ascending order at stride 38h. V208 at 1419b5a10 uses 48h and maps an extra flag bit. Both preserve bank pointers and unrelated flags. V218 uses the caller stride. 1419b35b0 reads provider +59, which 1419b36dc associates with EnableSegmentPreservation. The observed merged profile sets bit 7 in the aperture, independent of local preservation.

**[D]** The raw jump table 1418c9e44 confirms GDI subtypes 1–7 at 1418c9411, 9565, 95f5, 95f5, 955d, 9818, 96f5. The port's common local branch misses rejection of 6, independent write policy, usage and attributes. 1418c91ec also generates a type-5 descriptor with explicit segment, bit 50 and size qword. 1418d5a30 receives payload P+10 (1418c7f48), so its +ce flag access is **full P+de**. The P+ce size instead comes from A+1b0 through the copy at 1418d5c55..78, after 1418d0a1f replaces that field. Keep payload offsets and full-buffer offsets distinct.

**[A/D]** Guest REA verified 1418a363c passes zero to ordinary primary layout. 1418c9e60 sets layout bit 17 before provider callbacks at M+218 (height-dependent). The generator aligns physical pitch to 128 whereas 1418ca528 recomputes it at construction. 140da3700 tests active participants and feature +884 bit 10 before choosing the GDI 1/3/4 write subset. 1418cdec0 returns zero on the diagnostic path. The port defaults many formats to 32 bits. Recover the actual table and provider before claiming layout parity.

**[A/D]** 1418d5291 clears all 58h bytes of WDDM output and 1418d52e3 publishes an allocation handle. +48 is the address of an embedded 28h-byte hint zeroed at 1418ca311. 1418d5a30 writes original-selector-dependent low32 size, committed size at full +ce, committed minus one at +d6 and priority +8a. +de and +10a gain mode-dependent flags. On later failure 1418c8242 clears handles in forward order, with no demonstrated private-buffer restoration. The port misses embedded hint lifetime, some flag mappings and output serialization. Test multi-member failure and distinguish retained scalar fields from freed storage.

**[E/D]** Offline emulation of 1418cdec0 and 1418ccbb0 over 0..119, FourCCs and out-of-range inputs confirmed different membership for surface format versus bit count. Format 33 has internal code 20h but zero bits, as do both ATI codes with other internal formats. DXT2–5 have 32 bits. The non-7 zero-bit rejection must not be derived from the encoded NV format. Diagnostics were stubbed. 1418c9737 changes bytes per pixel to 1 for GDI 7 with zero bits, leaving the previously computed size code at zero.

**[D]** A second independent GDI format gate at 1418c9371 dispatches through 1418c9de0 and 1418c9dd4. Codes 21/22/28/32/33/119 go directly to subtype dispatch, 23/24/25/31/35/113 log then dispatch. Others except GDI7 zero set status c000000dh but still reach dispatch, so pitch output may change even on failure. The earlier zero-bit rejection still takes precedence for non-7. The port lacks this distinction. Seven callback failures remain before the producer/usage-hint edits, with 33 controls passing including failed-batch scalar retention.

**[D]** 1418c1a74 adds 218h to the adapter pointer before calling 1418c9ee0, missed by searching only literal stores. It sets the layout unit to 40h, height factor to 8, slots 8/10/18/20/28 to 1400db4c0/dbb80/db350/db3e0/dafc0. 1418c9f50 therefore branches above 512 rows on the constructed profile. The port uses only the initial linear pitch. Verify callback chain, later overrides, helper ABI and private layout bytes before adding the tiled projection.

**[E/D]** Isolated emulation of the 621.01 constructor, 1418c9e60, 1418c9f50 and concrete 1400db3e0/4c0/bb80/550 arithmetic returned 8,847,360 bytes at 1920×1080×4 (120 by 9 blocks, vertical exponent 4), compared with the port's 8,294,400. For 33×9×4 it returned 3,072 bytes and pitch 256 although the physical row has three 64-byte units. At 16384²×16 the full layout size is 4 GiB and +112 wraps to zero. Emulation includes a model of the indirect dispatch thunk with ordinary 2D parameters, no hardware. Unlinked bits 37/49 clear per 1400a4540. Type 7 bit 11 and type 5 still depend on M+1980. Scalar getters for +6e and +82 resolve to allocation bytes +74 and +7a.

**[A/D]** The second REA pass confirmed independent truncation in the short layout path, including the vertical exponent falling from 4 to 2 between 128 and 129 rows. A+75 bit 6 (cached) also updates F11 from A+75 bit 0. The port did not reflect this in the serializer. Adapter service factory 1419b1070 installs 140e98030. Slots +178 and +1b0 compare service +318 with 2300h and 3000h respectively at 140dee670 and 140dee7c0. Slot +148 (140dedee0) sets that field from the version chosen at 141939e0a and 14193a6ce. The port currently hardcodes bit 11 on GDI 7. Resolve the version and build predicates together.

**[A/D]** 14196bb43..bbe5 initializes adapter +3b48 to 1000h and +3b50 to 1bh, then calls RM **00801806h** with c0h bytes, replacing those fields from response +c and +4 respectively. The port's DMA_GET_CAPS stub clears even an 8-byte input and writes only 57/49 at +0, losing the allocation granularity. This is a second missing RM dependency besides action 12h → 20801342h. 1461e3e1e/3a/efb bind 1413f432b/c/d to WDDMv21Enable2MPageSupport, WDDMv21Force2MSizeAlignment and WDDMV21EnableDualPteForCPUVisible. 1461e5b3f/5bd6 explicitly change these before any override. 1400a6070 tests layout bit 17. Avoid conflating the factory wrapper's +8 discriminator with private P+1e6 standard allocation type.

**[E]** 12,405 offline surface comparisons with the actual Rust core and 133 format pairs matched the verified stock functions. Heights included every value 0 through 513, with additional runs for larger, random and wraparound dimensions. Internal selector replay with R/W/F 1/1/1 and an explicit system ID gives 1/1/0 for masks and packed preference. Explicit local yields 2/2/2. The type-5 test's original assumption that explicit always forces preferred was incorrect. Verify the full factory separately. 621.01 service slots confirmed bit 11 clear on both GDI 7 and type 5 for Windows 11 with version 2600h. Live active-source and linked predicates remain untested.

**[D]** Correction to the port's symbol for 00801806h. [Public NVIDIA DMA definitions](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/src/common/sdk/nvidia/inc/ctrl/ctrl0080/ctrl0080dma.h) identify the command as DMA_ADV_SCHED_GET_VA_CAPS. DMA_GET_CAPS is actually 0080180dh with a separate capability table contract. The public VA response layout agrees with 14196bb43 on c0h byte size, PDE coverage at +4 and big page size at +c. It also encodes format counts and descriptors, hVASpace, vaRangeLo, vaSpaceId and supported page sizes. Trace the Windows RM implementation and measure the implicit VA space. The current control's name and contents are both wrong.

**[D]** 1418a33a3..33cb initializes W+8 from M+10, independent of P+1e6. V50 = usage bit 2. 1418d65b6 imposes additional type-5 restrictions. 1418c8242 clears the successful prefix's handles. The new wrapper additionally nulls the freed usage-hint address on failure to avoid exposing a dangling kernel pointer. Keep this explicit safety divergence under review. No stock evidence supports the existing synthetic hResource prefix. Win11 defaults for 1413f432b/c/d are 1/0/1 (1461e5b2f..3f, 1461e5bd6), subject to runtime overrides. 140eb2d90 and 140ebc0c0 resolve the 00801806h and 20801342h RM controls to 14040c5e0 and 140411720 with c0h and 38h public bytes respectively. The latter dispatches via GPU +2678, slot +4c0. Device creation binds +2678 with identifier e1639h at 140121d20. The port omits this surface service.

### W04 · single-member segments and standard surfaces, offline implementation

**[V/E]** Windows 6/6 including 8 ABI, 115 core, 12 queue, 45 miniport callback, 10 ETW and 7 PE tests. Largest frame 824 bytes, no SIMD. The last two red tests exercised physical pitch reconstruction and independent extent/selector publication. Linux workspace and callbacks also green. [Segment roles](src/nvidia/src/segments.rs), [standard allocation generation](src/nvidia/src/surface.rs), [policy and serialization](src/nvidia/src/wddm_state.rs), [callbacks](kernel-wddm/src/dxgk.rs) and [regression cases](tests/miniport/contracts.rs). Modern and legacy descriptors, paging roles, SetRoot, context DMA mask, selectors, eviction and private field offsets changed together. The single-GPU profile uses the render-only path without linked or active display participants. Confirm this independently on real hardware.

**[Open]** No live result for these changes yet. Bounded short buffers, rollback hint clearing, indexed/linked and active-source policy, additional segment providers, type 44, type 6 on newer interfaces, load-time registry overrides, VRAM reservations, RM surface control, final page-mode transforms and compression, hint contents, class-specific flags, resource and open handle ownership still require work. The published 4 KiB baseline is only the ordinary fallback. Keep GMMU and private selector namespaces separate. The class of error is treating a final field snapshot as a construction algorithm and silently losing the preceding provider calls, coordinate systems and independent lifetimes.

**[A/D]** The wrapper at 14187cf60 clears hResource only at 14187d170 on failed adapter admission (M+f0c or missing +476c), returning c0000017h. Null M/D yields c000000dh. Neither 1418a3390 nor the ordinary CreateAllocation path shows synthetic success publication or a CreateResource flag test. The port writes 52450000h OR allocation handle. Add sentinels for both flag values and failed members before changing this. Preserve external ownership qualifications until all escapes through W+0 and DestroyAllocation have been audited. Zero count still reads the first valid header in stock and depends on the zero-size scratch allocator. The port rejects zero to avoid unsafe indexing. Status translation at 14187d038 preserves c000000dh, c0000017h and c01e0009h, normalizing other negative statuses to c000000dh.

**[A/D]** REA identified independent VA-cap dispatch and converter paths. 1402e99ce transfers only hVASpace from +a4, while 1402e9122 returns the fields except +a4 and +b4, preserving both 64-bit results. 14040c6f1 calls the internal VA lookup 1403d6ce0 then provider +110. Its intermediate representation needs separate proof. The 0080180dh table has a 0ch payload. The port unconditionally zeroes the full 00801806h buffer. On 2469, two live 192-byte responses matched this offline stub. Root/device cleanup succeeded. No named override for any of the three page globals, PBMM or segment preservation in 333 readable keys.

**[D]** The e1639h engine descriptor at 140f2b3b8 has constructor +10 → 1417f1490 → 1417f74e0. It calls 1417f3f10, which binds slot +4c0 to 140b0dd20 except for indices 25h through 29h, where 140096590 returns 56h. Follow the actual provider and chip index, including its dependent virtuals. No equivalent dispatch in the port.

**[D] Important dispatch-table correction.** A wider comparison exposes a one-record shift in the earlier RM attribution. The NVOC records begin **10h bytes before** the ID and length, with function and flags first. 14040c050 reads +a4 (00801806h), 14040c5e0 reads +c8 (00801809h). 140411720 dispatches a handler that zeroes 1808h bytes (20801344h), not the 38h surface control. Recheck 140415780 for 20801342h and 14040c500 for 0080180dh. The +2678/+4c0 engine investigation belongs to the 1808h control. Re-audit all inferred NVOC method associations against the concrete class array start, flags, payload layout and actual handlers. Keep earlier intermediate hypotheses for traceability.

**[VM/O]** Stock 32.0.16.2101 boot 20261216-202917 on the same RTX 5090, MTT 1920×1080, hardware scheduling enabled. Indexed differences against 2469 reproduced unchanged. No named allocation-setting override among 355 readable keys. The same signed-off probe as on 2469 compared **two 192-byte 00801806h replies**, implicit hVASpace=0, to the offline 2469 implementation, 272 bytes returned each, RM success and cleanup verified. Both returned the same **14 differing bytes**. VA bits 57 agreed. Stock returns PDE coverage 21, format count 1, big/ideal/compression bytes 65536, dual 1, big format size 256 with coverage 2097152, 4K format size 4096 with coverage 2097152, VA range low 65536, space ID 0 and supported size mask 20211000h. The port zeroes every field after VA bits. Physical support here does not establish an enabled WDDM feature. These are measured user-level RM replies, not inferred GSP traffic.

**[D]** Confirmed class +20 arrays via 140eb3300 → 140eb2688 (86 entries at 140eb26a0) and 140ec1ad0 → 140eb80f8 (1230 entries at 140eb8110), stride 20h. This fixes the offset ambiguity. VA caps handler 14040c050 calls 1403d6ce0 with +a4 and VA object slot +68, then writes +10 from the hardware object and +b0 from VA +64. Surface handler 140415780 calls 1403f2c50. Supersedes the prior handler attribution.

**[VM/O,D]** The GB202 implicit VA response's supportedPageSizeMask contains 4 KiB, 64 KiB, 2 MiB and 512 MiB. The independent [Blackwell GMMU capability](src/nvidia/src/mmu.rs) additionally lists 256 GiB. Preserve the distinction between the specific address space and hardware capability. Stock controls on 20261216-202917 matched the previous stock boot for 16 zeroed readbacks of 8 MiB each, 4 × 16 frames of 65,536 pixels and 4,096 direct/copy pixels with no mismatches. Query comparison still stops on NVDX private bytes. No new alerts.

**[A/D]** Guest REA confirmed the corrected command records. 00801806h exports 184 of 192 bytes. Preserve hVASpace (+a4) and padding (+b4). Prerequisites, explicit handles, cached/lazy and global VA-space selection, provider errors and the post-success compression/ID fields differ from the unconditional clear in the port. The measured +1d byte is 01, so the +1c value is **256**. 0080180dh requires length word 8, clears eight following bytes and conditionally sets bits 0, 3 and 4. Follow the resolved VA slot +68 and separate class lookup before implementing.

**[A/D]** 20801342h is a two-stage RM layout service missing from the simple allocation path. 140415780 → 1403f2c50 validates type and geometry, uses 140307010 to normalize page attributes, runs memory manager +170, then 140305bf0 → 1406e31f0 with transient bit 28. First failure retained. The second stage can publish attributes and kind even on failure. Successful alignment is an internal mask plus one, pitch publication depends on attributes. Independent WDDM rounding follows at 1418d23a5. Resolve providers and postprocessing before generalizing.

**[D]** Class 90f1h constructor 1417962c0 places the VA base at object+8 (cast target 140f5f328), table 140f17a58. Its +68 points to 140660590 → 140561420. The port skips both format lookups, their partial updates on error, and the per-MMU selection. Stock writes root high bit plus one first, then looks up leaves by shift 12 and the least significant set bit of the large page size (64 for zero), returning 28h for missing leaves. Table bytes are entry width times 2^(high−low+1), coverage the low 32 bits of 2^(high+1). The supported mask combines 4 KiB and the chosen large page with MMU flags +6710..+6712 individually gating 2 MiB, 512 MiB and 256 GiB. VA slot +58 → 14009f410 reads VA+68 and provides the low address. Writes skip reserved tail bytes. This explains the observed 256 / 4096 table sizes without fitting constants to the 14 differences. Confirm alternate classes and the envelope's initialization separately.

**[VM/O] W04 live comparison, 2470 vs 621.01.** Matched MTT 1920×1080 boots 20261216-203604 and 20261216-202917. Indexed segment count 3 and every compared role, group, standby and system aperture property now agree. The sole indexed delta is local index 1 limit 32,212,254,720 vs stock 33,750,515,712 bytes. Engine masks and sorted aperture limits agree, including one matching access denial with no payload. Both repeats on each driver have zero event bucket changes. The cross-driver DxgKrnl differences decreased from 159 to **71** buckets, of which 27 allocation starts and 27 ends. Both now show 01001002h preferences. Remaining differing starts have alignments (4 KiB, 64 KiB, 2 MiB) of (71,9,3) stock and (67,2,0) port. All observed starts paired with ends. Contexts still 7 vs 8, allocations 141 vs 127 and the HW vs SW submission paths still differ. The private query remains 4,669 mismatched bytes in 402 runs, same offsets as 2469. Repeated queries on each driver differ at 7c6fh..7c70h. The indexed repair does not change these.

**[VM/O] 2470 controls.** DriverStore SYS verified on 20261216-203604. Six private queries matched the offline model. Sixteen fresh 8 MiB buffers had no nonzero or stale marker words and no readback errors. Four 16-frame async/FP16 configurations matched all 65,536 pixels each. Direct/copy matched 4,096 pixels (digest e24025c5). The transport observer paired 73/73 TX and RX, 10 modeled allocations, RX descriptor 63 slots, zero missing sequences. Stock transport remains unobserved. The two live VA replies still match the incomplete 2469 model, so the 14-byte stock difference remains. No new alerts.

**[D]** Class f2h slot +68 (140f72378 → 140936220) returns zero without filling VA formats. Class fch (140ef51d8 → 1403eb930) returns 56h. 14009f410 reads VA+68 directly. The port currently has neither alternate VA selection nor a modeled relationship between Device and VA state. 0080180dh is an inline 12-byte object, **not** a pointer form. The first DWORD requests 8 bytes, matching [the public DMA command definition](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/src/common/sdk/nvidia/inc/ctrl/ctrl0080/ctrl0080dma.h) and 14040c554. The mask bits control independent pointer, sparse mapping and multiple VA space properties. Verify defaults separately from simple physical GMMU capabilities.

**[A/D]** Guest REA verified the provider 140561420 including first write before either format lookup. For 20801342h, 1406e31f0 normalizes attributes and kind, bypassing the auxiliary callback and reference activation with the query bit 28. The port lacks that distinction. Kind depends on type, compression mode and memory callbacks at 1403d8d40. Size/alignment arise earlier from the as-yet unresolved [GPU+2230]+170. 1418cc030 may multiply size and dimensions only when 1418d36d0 succeeds and object+1f8 exists. Resolve both providers and the guard.

**[VM/O]** The 2470 sentinel control run stopped at the coverage check. Four 00801806h calls succeeded. Nonzero output sentinels were cleared including +b4. All four separate valid 0080180dh calls returned RM 56h (unsupported) and 92 returned bytes, matching the fallback at the end of controls.rs. Root cleanup succeeded. No new dump or health alert. Preserve this as a failing control. Compare the same inputs with stock after investigating the status.

**[D] Class-wide RM method audit.** Following descriptors sharing 140eab850 with valid class links and tables in .rdata yielded 583 descriptors, 516 empty lists and 67 populated lists. All 2,227 method records have a matching class back-pointer and executable target, with 2,214 distinct command numbers, seven numbers repeated across classes and 39 payload sizes above 65535. These are distinct from the 666 outer WDDM escapes. Only 54 of 65 distinct constants in controls.rs occur in these lists. Check alternate dispatch e.g. firmware before concluding a method is absent. In particular 90f10101h is **16** bytes (140ec54f0 → 140564de0), checks the VA cast and obtains an object-backed 64-bit field at +8. The port equates this with a four-byte hardware version. Recheck all control names, selectors and widths, especially thermal, clock, FIFO, utilization and power controls.

**[VM/O,D]** The 2470 CDB trace on the original probe shows 11 NvAdmin escape calls, including all eight controls through probe_admin_rm_control_inline → send_admin_escape → DeviceIoControl, four 56h results for 0080180dh and successful cleanup. No new dump or alerts. The fallback is reproducible. The provisional scan counted a session limit (ffffh) outside the command module. Restricting to cmd yields **64** distinct declared commands, 54 present, 10 absent from these method lists. The separate 666-escape inventory is unchanged.

**[D]** 140121340, 140121580 and 140121640 select classes 22ad47h, 29362fh and 899e48h respectively. 1417be750 initializes +470 and +6710..12. 1417c1c73 initializes the three 0080180dh booleans by HAL masks. [GPU+2230]+170 resolves via 1417b2800 to 1406e2f40 on indices 25h..29h, otherwise 1409faaf0 → 1406e2f40. The latter first adjusts the minimum mask on compressed layouts. Both include compatibility checks for caller alignment and page mode absent from the port. Verify the exact GB202 selector.

**[VM/O] 621.01 boot 20261216-204247.** Same GPU, MTT, HAGS enabled and same exe as on 2470. All eight inline controls and root free succeeded. For 00801806h, 00h, 5ah, a5h, 00h initial fills with hVASpace zero changed 15, 64, 64, 15 bytes. Stock preserves **all 120 spare bytes** +2c..a3, the handle and +b4 padding. 2470 clears 188 bytes of each nonzero case, including all 124 spare/padding bytes. For 0080180dh, stock keeps the 8-byte count and overwrites exactly the 8-byte output with first byte **19h**, remainder zero. 2470 returned 56h on every attempt. Indexed local limit difference unchanged. No new alerts.

**[V] [D]** Before implementation four new tests fail on Windows and Linux with the existing two capability tests green. Both helper and inline paths reproduce the VA layout, untouched storage, DMA reply and early validation omissions. NVOC type 74bc71h (140ef4000) is embedded at GPU+40 by 14176169f. 141792810 → 1402cab80 stores HAL selector **41h** at +10 for (architecture 1bh, implementation 2) at 1402cacd2..e2. This resolves the ambiguous flag masks. Word group 2, bit 1 sets +470 to 64 KiB, +6710 and +6711 but not +6712. DMA pointer, sparse support and multiple spaces are all true. Memory manager +170 uses 1409faaf0. 90f10101h returns an internal format object reference, so exposing a kernel address on the wire would be incorrect. Trace external access separately.

**[D]** 14055b780 → 14032f980 chooses the highest installed format version for zero, or an exact match from 1/2/3. It selects shift 16 or 17, defaulting via +470 then 65536. The large size at +a8 comes from the selected layout's supported leaves (1400ffbf0 & 30000h). Default lower bound is independently initialized at 14055b9ef. GPU VA lookups concern local per-client state. The port's NvAdmin inline path calls the local RM server, but the same R620 capabilities can take a flat GSP route with an internal client/device via D3DKMT or pointer-marshaled NVOS54. 00801806h/0080180dh have concrete stock CPU handlers. Exercise all forwarding decisions as well as successful writes.

**[A/D]** For 20801342h, GB202 selector 41h uses 1409faaf0 → 1406e2f40. Secondary page code 0/1 → 2 MiB, 2 → 512 MiB, 3 → 256 GiB with per-page enable gates. Incompatible nonzero caller alignment with flag bit 8 yields 1fh and clears internal alignment. Otherwise compatible alignment can raise returned alignment without changing the size-rounding quantum. Independent compression and WDDM rules still apply. These operations differ from the existing fixed 4 KiB baseline.

**[D]** Explicit hVASpace resolution at 1403d6d29 → 1401c4ff0 turns failed lookups into 57h and failed class checks into 33h. 14027bc87 independently returns 57h for missing objects. The ABI constants currently encode OBJECT_NOT_FOUND as 39h (invalid owner) and INVALID_CLIENT as 1dh (invalid access type). [Public status names](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/src/common/sdk/nvidia/inc/nvstatuscodes.h) identify 57h and 23h respectively. Check the client path and preserve context-specific status translation. The wrong constants affect RM, GSP and WDDM code.

**[A/D,V]** 1401c4ef3 and 1401c4d3e call 140272bc0 then map a client miss to 23h. The former propagates the distinct object status at 1401c4f0f. 14026dbfc instead returns 33h before translation. 1401c4ff0 maps either lookup failure to 57h but the wrong class to 33h. Eight failures now reproduced on both test hosts, including the R620 GSP forwarding decision. 1417616f1 and 14179282b confirm GPU+50 as the primary selector word. The RM page selector and the subsequent WDDM selector are separate. 140307010 can choose 4 KiB even if the second-stage WDDM alignment later requires 2 MiB. Follow GPU+aa2 and the allocation's original flag bit 0.

**[A/D]** Resource 90f1h constructor 14173fff0 → 140565750 selects new, GPU-provided, global or shared VA and retains VA references on duplication. The port only records class/handle/parent. It drops the selector, flag translation, span, page choice, VA lower bound, Device mode checks, output range and shared lifetime. 140565e4a forwards 38h bytes. Need exact external size and destruction path. The separate RM command handling now targets implicit 0080h devices first, keeping explicit lookups distinct and failed references unchanged.

**[V/E]** The four initial and four additional regressions now pass in Windows and Linux. Differential instruction comparison (synthetic object hierarchy and memory only) yielded zero mismatches in 257 HAL selector initializations, 2,688 DMA table queries and 4,328 VA layouts, including missing leaves, 64/128 KiB formats, 64-bit addresses, multiple table entry widths, nonzero prefill, ID and compression fields. Stock instruction paths 1417be79b, 1417c1c73, 14040c554, 140561420 with actual leaf recursion 1400ffd60 and success postamble 14040c1c4. Context prerequisite assumed true, memory clear implemented by the harness, diagnostics excluded. No claim of active device verification yet. Explicit VA creation and ownership remain open.

**[VM/O + V]** All eight stock 00801806h/0080180dh inline replies now match the CPU implementation at a543a86 byte-for-byte including the full set of nonzero sentinel cases. Successful cleanup. This compares the new CPU model to live 621.01. The explicit VA allocation probe initially stopped after successful RM allocation and before querying because the harness compared a 140-byte completion against only the 128-byte inner request. The outer NvAdmin header contributes 12 bytes. Client cleanup succeeded and health remained clean. No explicit query coverage on the first run.

**[D]** Device constructor 1417348e1 → 1403d9ae0 (parameter +30h) → 1403d9400 stores the mode in Device+1d8. 140566423 and 1408491d3 both release through 1405bab30 → 1403d6a20. Destruction occurs only when +60 is zero. The Rust handle table has no such VA ownership model.

**[VM/O]** Corrected 90f1h probe on 621.01 boot 20261216-204247 completed four 56-byte allocations, eight 192-byte queries, four frees and root cleanup. Returned byte counts 140, 272 and 76 respectively include NvAdmin headers. For both new defaults (selector 0) and Device reference (selector 3), stock writes span 2^57−65536 at +8 and low 65536 at +28h. The core at a543a86 leaves both zero. With 64 KiB requested and span and start both 4 GiB, stock preserves both and query +a8 is 0000000100000000h. Both initial fills per case produced matching defined fields, preserved +a4, +b4 and 120 spare bytes. All space IDs were zero, mask 20211000h. The current explicit control returns unsupported on all eight. No health alerts.

**[D]** 14032d930 populates both 64/128 KiB profiles at format +520/+528. Each 0d8h-byte record contains seven nodes beginning at +30. On 41h the MMU callback at +1c0 resolves via 1417bee27 to 140a34f10 → 140a33110. v3 nodes span [56,56], [47,55], [38,46], [29,37], [21,28], [selected shift,20] and [12,20]. Entry widths are eight bytes except the 16-byte dual PDE. The 2470 model exposes only one 4 KiB indexer. The selected VA table must derive from allocation state, independently of the maximum supported address width. 14055e4ac and 14055e4d5 reject lower bounds above the high or an inner limit above the outer high.

**[D]** The current fixed RM tables recycle a live unrelated client and all of its objects on pressure. Duplication copies only the class. Non-root free only clears one entry. This conflicts with the observed reference ownership at 1405659ba and 140566423. Audit pressure handling, descendants, duplicates and release paths for stale references before landing VA state.

**[V,D]** Seven more pre-fix regressions reproduced under Windows and Linux including two live-derived cases. Synthetic cases exercise invalid creation, Device mode, duplicates, root release and exhaustion. 1408491f0 confirms deferred Device setup. It stores sharing client, flags and span, adds inner limits only with bit 11, rejects bit 3 with zero span and leaves +1a8 empty until first use. 14055b9df selects the profile maximum when the computed inclusive high is zero, before the default low substitution. 140566080 rejects wrapping high values below the requested low. Selector 3 uses the Device VA without the new-space range and page checks. 140565f35..f53 write span and low on success. 1403d7180 and 1403d6a20 increment and decrement a separate reference count.

**[A/D]** Client lookup at 14026db30 uses 1,024 ordered buckets and full handles. Bucket count does not determine capacity. 140271520 checks client state, source and destination parent (57h for missing references) before handle validation and duplication. 140271da0 → 14026f8e0 then 1402728a0 processes multiple references before releasing the requested reference. Root removal uses 14026dd70. A null reference can result in a successful free on certain paths. Neither recycling another live client nor single-entry deletion models this behavior. Examine relationship tests, collision status and resource accounting. The fixed local table's exhaustion status remains unverified.

**[D]** 14027b17c builds a duplicate request with the actual source reference. The class-only copy loses this state. 1404025f0 begins at the immediate parent, 14027bf80 separately recognizes equality. 14026f8e0 collects children and secondary links before reference destruction at 1402728a0. 14026dd70 removes the client from its bucket and decrements a reference count. 14027adc4 yields 1ah after exhausting automatic candidates, while explicit selection forwards the client +78 status. Neither the local bounded table limit nor cross-client secondary links can be inferred from that automatic search.

**[D]** 14032f980 chooses the highest populated profile, selecting +520 for 64 KiB or +528 for 128 KiB. These have 32 or 16 entries in the large-page branch. Support predicate 140a34270 remains to be checked. Correction to provider search: 1406ea890 **releases** +2d0. Its initializer and the compression value at +14 remain open. 14055d030 reserves the inner inclusive bounds using exponent 15h. Identical reported bounds alone do not demonstrate shared mappings.

**[D]** 1402798e0 accepts zero or client as the root-like parent and returns 57h for unresolved ordinary parents. It constructs with the original reference in context +18 before the depth check (16h), child insertion failure (1ah), and conditional finalization. Failure removes any parent key and releases temporary resources. Previous alloc_object did not check the parent, bounded depth or construction failures. 140a34270 accepts exactly profile 3 for 41h. 1409419a0 requires both start and inclusive-high+1 alignment to the reservation node. The fixed 512 MiB inner range is aligned to the 2 MiB node. Control replies alone cannot prove the reservation actually exists.

**[D]** 140279dec initializes depth zero. 140279bd8..be5 sets parent depth +1 and rejects seven (16h). A missing zero parent remains unlinked, a resolved client root contributes depth. 14027adf0 initializes the client handle search at caf00000h with 80000h candidates and counter zero. Client vtables 140ef4a40 and 140f16618 both map +78 to 14027ca50. This validator rejects zero, client equality and explicit requests inside an enabled reserved interval with 33h. Nonempty lookup yields 19h, correcting the port’s 63h. The ordinary zero *request* is instead handled by automatic selection in 14027ac80. Confirm overrides, external writeback and interval state for the shipping class.

**[D]** 1402c5fe5 invokes handle selection then normalizes zero parent to the client at 1402c5ff4 before ordinary construction. 1401cde60 selects an alternate caf40000h/40000h interval via 14027c330 under 1401aa340. 14055cc20 visits selected levels in low-bit order. 1409402d0 uses an entry state plus operation flags to skip, transition or subdivide, including recursively filling uncovered portions. A universal overlap test or a successful VA query does not describe this behavior. Exact allocation-backed transitions remain open.

**[D,V]** Three further regressions reproduced on Windows and Linux and passed after implementing ordinary selection, collision and depth checks. Follow-up REA corrected two details. 1401cde99→14027c3a0 always reserves c9f00000h..c9f7ffffh for the derived client's explicit requests. 1402c5d22 checks the original parent **before** 1402c5fe5 selects a handle and before the later zero-parent substitution. Equal client/new has a separate descriptor check (possible 36h). 141996c70 cited by admin.rs is inside an internal 90f1h construction path through 141960260, not established evidence for the administrative-device multiplexer. 14194bab0 records metadata. Pointer NVOS21/64 allocation parameters for Device/VA have no corresponding typed setup or successful output copyback in the Rust boundary.

**[A,D]** 1400f4700/1400f4780 identify 234 RM allocation descriptors of 38h bytes at 1411e80c0 before runtime initialization. +4 supplies the internal class via 1400f4770. +10h gives 4 for roots, 38h for Device/90f1, 4 for Subdevice. Device +18h list contains 37a701h (root), Subdevice e0ac20h (Device), 90f1 e0ac20h and 4b01b3h (Device or Subdevice). 1402c5fa4 compares the parent's internal class to this list and returns 36h on mismatch. The class-agnostic port can put these objects under arbitrary parents. 140673780 can rewrite parent for a different descriptor family, 854293h. 140e1f520/970 and 140e1fff0 forward a common buffer to 14188ffd0 or 1419ac0b0. 14192c8cc uses dispatch record +8. 141960260 builds a separate internal NVOS64-shaped request.

**[A,D]** At 14192d58e the category table starts at 140e9dd38. Category 5 points to 1419f5d80. Its 26 entries have stride 38h, with ID, size, category, flags and handler at +0/+8/+10h/+18h/+28h. 05000003h → 1419317f0, 21h/24h → 141892f50, 2ah → 141931690 and 2bh → 1419317c0. Header plus 18h or 14h is a minimum for the last two. +8 in the *category* record is a separate dispatcher. 1402c5f16 includes a same-class child check via 140402350 for selected classes before 1402c5fa4. This is distinct from the later collision status at 14027ca50.

**[A,D]** Inventory of 234 unique public class keys yields 116 internal types and 15 distinct parent lists. All 234 type words match their class metadata. The 140-entry measured GB202 class query shares 139 keys with the allocation table. Query-only 0050h and 95 descriptor-only entries require separate treatment. +15h is nonzero for 174 rows including Device, Subdevice and 90f1. Their same-class check is skipped. Only five rows bypass the parent list (2, 5, 78h, 79h, 7eh). The static rows are sorted at initialization by 1400f47a0. Lookup membership does not imply caller eligibility or a working implementation. The existing 00deh test attaches directly to Device, while the ordinary descriptor requires a Subdevice.

**[E,V]** Explicit-VA milestone. Differential x64 emulation used 140566004..01f, 140566080..0d5, 14055b9df..bb3c, 14055e4a8..501 and the two final writes with controlled caller state, profile 3 and mode bits. 10,340 cases including 3,786 valid ranges matched the Rust status, start and span. Logging calls were bypassed. This tests arithmetic only. Repeat of 257 HAL, 2,688 DMA and 4,328 VA cases had zero mismatches. All 54 RM tests passed on both platforms, including 13 explicit-VA, reference and pressure cases. The reservation regression also failed before correction on both. Windows validation passed 6/6 with 138 core, 8 ABI, 12 queue and 45 offline miniport tests, 10 observer tests, 7 PE tests, 824-byte maximum stack and no SIMD.

**[V]** The R620 inline path now tracks lazy Device references and explicit 90f1h creations, selections 2/3 and duplicates. It retains referenced layouts across source release, selects large-page geometry, writes actual lower bound and span, rejects failed constructors and frees descendants without evicting unrelated clients. Ordinary handle selection tracks each client and the explicit reservation. Remaining work includes class-specific parent/instance rules before handle validation, non-default global policies, selector 1 and privileged flags, NVOS21/64 parameter transport, exact cross-client eligibility, secondary links and real mapping/provider effects. The new state describes RM-visible layout and lifetime. It does not itself install GPU page tables. No new hardware claim yet.

**[VM/O,V]** Reference 621.01 boot 20261216-204247, probe 94EDC0D2…9433, CPU comparison a529286. Seven allocation replies (header and 56-byte parameters), fourteen 192-byte VA replies and seven successful frees. Zero differences. Stock selected caf00000h and caf00001h for the two zero handles even after intervening frees. Explicit 128 KiB layout matched under both fill values, as did the existing four layouts. Root cleanup succeeded, no new alerts. This confirms default selection for this guest and exact successful writeback. Installed candidate comparison remains separate.

**[D]** Correction on group 5 dispatch. Command +28h supplies **Boolean validation**, not execution. 14192bc80 at category +8 calls adapter virtual +c0. 1419317f0 accepts total lengths 50h and 60h for 05000003h. 1419317c0 requires exactly 44h plus parameter bytes. 141931690 checks class >=2, ordinary length 48h+N, an alternate format for marker 77fef81eh and 1400f4880 per-class size and optionality. The port accepts excess data and omits class-size validation. 14192d410 and 14192d700 have separate signed classification errors, distinct from the RM status and NTSTATUS. 1402c5cde returns 36h for own-client handle with nonempty class parent list before the validator's 33h. The existing test that expected 33h for that complete allocation only exercised the later validator rule. Amend it to cover both levels.

**[D,V]** 1400e9080 → 14011ca40(0) slot +10 initialized by 14011cc20 → 1402c50a0 → 1402c4d70 → 14026ffc0. 1402c5001 copies the selected handle back to NVOS64 after dispatch even on a later failure. The port updated it only on success. The distinct pre-dispatch failure is unchanged. 1402c5800 stages inputs before construction. 14192d89b returns classifier −14 on validator rejection. 14192c588..606 builds a 30h header and 14192caae writes the classifier at +2c. Three red regressions reproduced in Linux and Windows for class lists, aliases and inline malformed packets.

**[D]** Adapter vtable 140e98a20+c0 → 1418bfef0 → 1418c3e40 (two switches). 05000003h dispatches at 1418c4280, 2ah at 1418c4710. 1418c49a2..4a14 uses ordinary payload +48, status +44. Execution of the extended form uses +50+M for parameters, +4c for status, optional four auxiliary bytes at +50 when M=4. This corrects inferring execution offsets from the earlier validation pointer. On an inline RM failure the header reports −1, length 30h, status still in payload. Success restores total size and sets +2c to 1. 1418c4b28 fills a zero handle only on success. Direct NVOS64 copy-out in the earlier note concerns a different layer. 1418c5090 handles inline control separately, with single versus broadcast differences. Stock rejects B0CC0110/111 before dispatch. Current Rust sets +2c success for every handled RM failure.

**[A,D]** Re-extracted all 666 escape sizes and mode words from the twelve populated family records. All IDs and low DWORD access flags agree. **Eight sizes were clamped to ffffh** by the Rust u16 field. Correct sizes in hex are 01000163=1004c, 07000090=35bb8, 07000208=1adf8, 07000124 and 07000125=3060b8, 0700019e=40070, 07000236=75500, 0700023c=26348. 14192d623 compares nonzero sizes for equality except variable modes 101h through 103h and a mode-zero header exception. 44 descriptors use 103h, 461 use 3, 96 use 1, 52 use 2, 8 use 10h and 5 use zero. The port kept only a minimum size. All command records have +28h populated, with 115 distinct validator targets. Unknown-command fallback still equates registration with success. Behavioral validation and actual execution remain separate work.

**[D]** Follow-up 1418c4b33 restores the incoming hRoot and hParent (including zero) on inline success, 1418c4ba8 overrides hNew from the returned root parameter. 1418c462b does the same in 05000003h. NVOS21 only copies back status from a local expanded argument at 141960221. NVOS64 passes the argument in place. The port rewrote the input hRoot, and its own root fixture depended on that mutation. 14192c588 preserves section, command, +14h and +20h and clears +18..1f and +24..2b. 14192d85d writes the sign-extended caller byte before the validator, hence late −14 differs from early −14. Mode flags +18h additionally bind device and context, not currently conveyed to the Rust dispatch. The C0h header size on −12 is a reported value only. External buffer span remains under review.

**[D,V]** All seven new tests reproduced before edits on both platforms. The first full Linux run then rejected wave16's 0100002bh packet. Its fixture sent 48h bytes while the stock descriptor and recorded UMD caller require 54h. Validator 14192dea0 also requires a nonzero first input DWORD and compares +34h and +38h to adapter v270 and +ef4. Existing code labels this PCI location, accepts a zero request and invents a domain/bus/device tuple. Verify the actual command endpoint before keeping that assumption. 1418b71b0 forwards through adapter +b8, retaining the ordinary C000000Dh on classification errors, distinct from handled RM failure.

**[D]** Context release 140e10391..10442 conditionally decrements +458. Non-last returns immediately, last rechecks ownership and can invoke v138, clear +460 then v18. 140e12a50 releases distinct +178/+138/+158 handles. 140e10464 selects 3000/100/1c8 directly for mode 3 and modes 2/4 without S. Otherwise both S and adapter v278 descriptor are needed. The port has no corresponding per-peer backing teardown and unconditional context release is still open.

**[D]** 0100002bh is **not** proven PCI identity. Adapter slot +d8 table 1418bd3a4 selects 1418b85ec → 1418c3d00. −1 at +30 selects the current adapter, other inputs resolve through 140df7510. Output +3c/+40 derives from adapter +f08/+f14, +44 is 0ah, +48 comes from adapter +f1c indexed by node and physical adapter or zero, +4c receives a global QWORD. Equal-to-count indices pass validation but both reset on execution. Investigate the writers. 14198acf0's 08de0008h branch passes IRP+40 into 140e1f520 and uses the output length only for a nonnegative return. 1418803b0 supplies byte 1 to 14188ffd0 for KMT.

**[D]** Confirmed 0100002bh is a counter query. 140e41e41 increments +f08, 140e3215d increments +f14, and 140e56096/140e56e62 increment the node/physical entry at +f1c. 1419382c4/2e2/334 exchange these fields. Global 1413f3928 is stored by 140dfac7e immediately after HAL KeQueryPerformanceCounter at 140dfac78. The Rust bus tuple cannot reproduce these transitions. Check the enclosing operations, guards, reset and timestamp scope. The previously noted synthetic test has only verified its own assumptions.

**[D]** Guest REA and 14198aef0..af44, 140e1f8dc..91d, 14192d85d, 14192c585..606, 14192c7c1, 14198b376 resolve the transport split. 08de0008h requires input ≥3ch, output ≥input and N ≤input−12, in order, else C0000023h and zero Information. After adapter checks it rejects flags bit 7. Successful completion reports the full output length. KMT supplies 1 and administrative IOCTL supplies the signed requestor mode for NVL +14h only after early checks and before the command validator. For ordinary requests a classifier rejection sets C000000Dh and zero Information even though it reconstructed a private header. Capability −23 and accepted inline handlers have their own outcomes. Our direct dispatcher and administrative wrapper conflate these cases. Test both layers independently.

**[D]** 140df7510 selects an active type 1/4 adapter by +c30 or the current adapter for selector FFFFFFFFh. Unknown selector at 1418b85ec yields −18. The 0100002bh query samples each counter independently, without intentional consume. Adapter-local reset 1419382be..35c leaves global timing intact. The 140dfac78 sample precedes diagnostic buffer validation even on collection failure. Original triggering events and registration still under review.

**[D,V]** Of the 666 escape descriptors, 85 require a Device, 17 require a Device and Context, 9 combine both masks, 1 requires a Process, and 554 have none of these three requirements. Stock 14192d742..787 orders missing Process or required Device (−13) before missing Device/Context for mask 2 (−14). Both precede the mode write. The port's generic signature check accepts any NV prefix, and admin NVOS54, KMT pointer controls and live GSP inline control can enter handlers before full classification. The expanded Windows regression run failed 11/11 on the old port. Offline stock-vs-Rust comparison on the candidate matched 476 size/optional queries, 54,054 ordinary child/parent pairs, 5,250 size-mode cases across all 666 descriptors and 6,584 inline envelopes. This excludes A0BD device state, class-specific constructor effects and real I/O.

**[D]** 0100002bh successful header +8 remains 30h, +2c=1 (1418b8613..623 → 1418bd374). The saved request length is independent. 1418c1b7f..1e07 initializes two scalars, 31×8 DWORDs and 16 history records. 140e41e41 counts recovery phase 2 before potential failure at 140e42276. 140e56096 and 140e56e62 count validated engine reset attempts before synchronized work or object enumeration. 140e3215d counts **filtered** channel faults, even after retaining 16 records. This is a separate limit from the literal ten at packet +44. No equivalence to a PCI address or all OS fault notifications. Confirm registrations, association of channel faults and lifecycle before attributing counts.

**[D]** Registration 100h → 1418878c0 → 1418a3820 gates phase 2 on active +476c. 250h/3a0h select 140e55ed0/140e569e0. Validation 141964300 checks capability bit 28, +58, active state, recovery mode, +f10, node and imported predicate. Current ResetEngine publishes software fence values, ResetHwEngine resets whole software state, neither verifies these guards. No stock recovery or completion claim. 118h/5f0h select 140dfabd0/140dfa890. Ignored calls can bypass 140dfac20, invalid outer calls return C0000001h. The port currently returns unconditional success from CollectDbgInfo. 140dffc5e..85 can set suppression byte 3 for flagged nodes without +8c8. A failed enqueue can still count at 140e32f81. No one-to-one OS fault mapping. 140e28e50 copies all 16 records, outside the counter clears in 141938030.

**[V]** The candidate implements the ordinary allocation registry and parent/lifetime checks, 666 size predicates, inline envelopes, four exact client tags, WDK handle-presence guards before GSP or pointer routing, caller mode and administrative length/NTSTATUS split. The former signature fixture used a short counter packet and an assumed PCI bus. It now tests the four tags with the observed c0h adapter query. Separate counter corrections pending. 67 RM tests passed on Linux and Windows. Windows validation passed 6/6 including 151 core, 45 miniport tests, pure Rust build and PE gate. No new guest driver load. Outstanding paths include adapter capability/virtual checks, individual command validators, pointer and rights transfer, specific constructors, history and recovery accounting. These changes do not establish full parity of any of these subsystems.

**[O]** Stock 32.0.16.2101 boot 20261216-204247, comparison planned in c7d85ac. Four successful 0100002bh calls reported **96** bytes including the admin prefix, internal size **48** for an **84** byte NVL request. Caller mode 1, status 1, selector FFFFFFFFh. [0,0] with two fills and [0,1] returned [0,0]. [1,0] retained both inputs. Counters and global timestamp were zero. +44 returned ten. In contrast, no header differences against the full-length model on ordinary root/device/VA allocations, controls and frees. All seven VA objects, both automatically chosen handles, 14 VA parameter comparisons, frees and root cleanup matched the candidate. No health alerts. This measures the quiet state only.

**[D,V]** 141964300 receives physical EngineOrdinal then NodeOrdinal. Physical adapter v58=1400a45d0 requires engine below +ef4 and populated +6628[engine], before testing node count. HAL import 140e5da80 resolves the last guard as KeGetCurrentIrql; nonzero returns C0000001h. Shared generation increments before validation on ResetEngine. 140df6250 can clear +476c under a hardware-state branch and issue 20800167h. Recovery readiness requires its own investigation. Diagnostic 140dfac20 samples global QPC before checking pBuffer and 20h minimum. It starts an NVCD header, builds RM state then a directory, OS/adapter and optional stages, appends a terminator, publishes length and an additive checksum only on success. Each enabled stage can fail after partial writes. Current driver has no such serializer. Both new recovery packet tests and both miniport tests failed on Windows and Linux before implementation.

**[D,E,V]** Two packet, two callback and a separate rejection-order regression failed before the change. Using synthetic adapter state the 621.01 validator 14192dea0 and reader 1418c3d00 matched 2,160 Rust cases, including exact payloads with nonzero reset counts, engine counters and collection ticks. The 141964300 ordinary path matched 360 acceptance and NTSTATUS checks with the real +58 and +270 getters, stubbed logging and injected IRQL. This holds the feature bit enabled, mode idle and +f10 clear with five advertised nodes and one physical adapter. No evidence of fault injection or actual TDR handling.

**[D]** Further guest analysis associates +476c with removal and a possible subobject at +45c0. 141936503 installs a backpointer. Follow 1400f3d10 before equating this byte with started state. +c30 identifier also requires the producer. First NVCD stage 1400e5de0 depends on global RM ownership. No evidence permits an invented empty stream. 1419455a0 can clear selected state. 140e28480 selectors 1/2 traverse retained kernel history backwards. The real histories, nested serialization and success path are outstanding.

**[V,E]** Corrected the false bus lookup to read adapter-scoped counters, independently sampled engine ordinals and shared diagnostic QPC with the 30h header observed above. Both reset DDIs now share the physical, active lifecycle, node and IRQL checks before modifying output. 51 emulated NVCD header initializations matched 140dfac7e..acd5 across fills and 64-bit capacities. After a red 32-byte boundary test, Windows 6/6 passed with 153 core and 49 miniport tests. A missing nested RM serializer now leaves an incomplete header and returns C0000001h. It cannot produce a usable diagnostic dump yet. No live crash or reset was induced. Channel fault filtering, special modes, capability and hot removal state, hardware fence reconciliation and the rest of NVCD remain open.

**[D]** Selector producer resolved. 141937300 queries 201h (32 attached GPU IDs) then 202h (40 bytes per ID) until FFFFFFFFh, skipping unsuccessful ID-info responses. The first successful +8 matching adapter +461c supplies +c30 from +0, +c34 from +20, +c38 from +1c and +ec8 from 1 shifted by +c. 140df7510 matches that selected ID. The port synthesizes bus<<8 and the same ID for enumeration, without this per-instance resolution. Trace the actual provider at 14010be70 and 14010d370. 141875000 and four sibling wrappers only read availability +476c through local aliases. Its interpretation as live removal state remains separate from scheduler capabilities or administrative policy.

**[O,VFIO]** Under plan 100469d, stock boot 20261216-204247 against 2471 boot 20261216-215832, signed package 19bbe46. Normal Windows guest restart, active DriverStore hash verified, no new alerts. Stock against the offline model first stopped at the same 4,578 private bytes as in the 2470 cycle. Cross-driver direct private response comparison now finds 4,668/52,728 differing bytes in 402 runs. Only the membership of 7c6fh changed versus 2470, inside the two-byte same-driver variability at 7c6f..70h. No progress inferred. Node count still 5 vs 17, 11/12 clock words differ, both identity relations match. Indexed segment differences remain local limit 32,212,254,720 vs 33,750,515,712. Apertures and compact masks agree, including one matching denial. Each same-driver DxgKrnl repeat was stable. The 71 cross-driver event groups persist, including 8 vs 7 contexts and 127 vs 141 allocations. All observed queue starts have matching ends.

**[O,VFIO]** Build 2471 on GB202 passed six direct KMT-model comparisons, 16 new 8 MiB heaps (33,554,432 zero DWORDs before write, no readback mismatches), four async × precision graphics/compute combinations (262,144 pixels) and a direct/copy 4,096-pixel pass. Digests matched stock. Implicit 00801806h ×4 and 0080180dh ×4 matched stock for all fills and reused input, including the 2470 status-56h regression. A second matched run reproduced all four quiet recovery records and internal 30h sizes, seven Device-owned explicit VA allocations and frees, both generated handles, 14 VA controls and root teardown. The control probes recorded zero differing payload bytes. This establishes the tested cases only. The custom GSP observer matched 73 TX with 73 RX, 19 first seen on RX, ten role comparisons and zero final cursor deltas. Stock GSP traffic was unavailable. The role comparison uses a static reference. Neither these results nor correct graphics digests establish game or power-state parity.

### 2026-12-17 • Game measurements under plan ccc73a5

**[O,VFIO]** Signed 2471 boot 20261216-215832, MTT 1920×1080, Cyberpunk 2077 built-in D3D12 benchmark. Three runs without screenshots averaged 20.454, 20.598 and 20.200 FPS over 1,369, 1,380 and 1,362 frames. Median average 20.454, median 1% low 9.471, average-FPS spread 1.95%. Recovered the three **historical** 621.01 reference frame streams by matching the saved game JSON hashes to the original result directories. All 58 compared report fields agree. Reference median average 70.499 and median 1% low 57.937. The candidate runs at 0.290× that reference. Settings SHA-256 80C95F0DDD581E75897242A4D3A8FA8CF84E17591A01D53FF60C4D725F5D7498. The game reports 30,720 MiB and unknown driver version on the port vs 32,187 MiB and 62101 on stock. A separate visual pass showed a rendered outdoor city scene and was excluded from timing. Health checks passed. A fresh stock series, matched visual comparison and actual GPU clocks, utilization and power under load remain open. Do not infer an optimization or a power cause from FPS.

**[D] RM identity.** 14010be70 walks manager mask +764 in index order, validates live entries and emits stored GPU +df4 IDs followed by FFFFFFFFh padding to 32. 14010d370 translates 202h through a zeroed compact record. 14010d3e0 requires an exact eligible ID even for zero. Missing object or instance 20h gives 1fh, lock or context failure gives 2fh. No copyback on failure. Success preserves +10..17h and writes flags, device, subdevice, SLI state, board, GPU instance and NUMA separately. The port substitutes a default ID for zero, accepts unknown IDs, assumes board ID equals GPU ID, sets fixed flags 3 vs 1 for its two layouts and accepts a short legacy layout. Stock composes bits 0..8 from live memberships, activity, peer count, object fields and policy, including priority among the upper two bits. A single observation of flags 1 cannot resolve this family. Verify the compact dispatch, ID and board assignments, state providers, packet-size boundary and live inputs before changing it.

**[D] P01–P05.** 20801037h dispatch 14017c6f0 uses a Subdevice method at +198h. Constructor 14173c250 and 141739e10 select through descriptor 34a6d6h, word +10. Selector 0 at 140543f80 timestamps existing GPU-indexed CPU-visible telemetry, reports three domains and repeats GPC as active. Selector 2 at 140488e20 requires an enabled monitor, resolves a collection entry and requests descriptor range 300420h for 1778h bytes, then consumes a ring of 250 × 18h records with 8 bytes of metadata. The default at 14017cbd0 returns 56h. There is no demonstrated fallthrough between these sources. 1405392a0 can request one sample, scale domains by factors, preserve a snapshot on empty and invalidate its timestamp on error. The port's fixed values implement none of the source selection, freshness or failure logic. Confirm the active role on GB202, memory ownership and reader before using those clocks in any conclusion.

**[D] P01–P05 follow-up.** 1406f5690 → 1408d5320 on the 20801037h selector-2 path validates a descriptor and first QWORD. It does no refresh or transfer. 1408915e0 consumes an existing mapped record buffer. The reader clears count and publishes generation before availability tests, handles empty producer FFFFFFFFh ahead of bounds, rejects out-of-range consumer or producer with 2ch and resets effective input position on generation mismatch. Unchanged sequence in the same generation gives no records. It advances the cursor before validating mode (invalid 3ah). Mode 1 copies the latest sample. Mode 0 returns ordered, possibly wrapped history with full-ring detection based on unsigned wrapping addition. Stock 20809004h also has a separate domain control route, including a conditional 94h-byte request via 140376d60. Without the producer, sampling epoch and mapping lifetime, populating a successful response from constants would conceal this difference.

**[D] Identity lifecycle.** Confirmed from method records 140eb0890/8b0/8d0 that **203h** (8 B) maps to 1402dc2e0 → 14010d6f0, the locked 32-entry initialization-status lookup with missing-ID 1fh and unset-status 40h. **204h** (4 B) maps to 1402dc1f0 → 14010c6f0, the live mask of device slots with nonempty GPU membership. **205h** (32 B) dispatches to 14010d3e0 directly. 14000b5b0 returns false here so dynamic NUMA is inactive on this path. 140109370 matches manager record +58h by identity, 141761590 → 140120d70 initializes GPU and board IDs from the same stored ID, then 140110b20 can revise the board alone for selected topologies. GPU instance, assigned device instance and mask are independent. 1401841f0 invalidates membership with device instance 20h. 1400f5d35–d86 → 140123200 combines a domain, bus and slot byte before insertion via 14010fa70, with a separate zero-location fallback 140123260. The port's simple bus shift can coincide on the test machine while omitting that resolution, membership and status lifecycle. Inspect 214h and related caller paths together.

**[O,VFIO]** Under 160a068 on signed 2471, Togges D3D12 lab slot B, stationary Walk prompt, MTT 1920×1080, identical High settings hash FA313B1DD4D2AA14979F0476B3E706989317237B89412DC0BE4CB422DFEA9567, scale 100, VSync, smoothing, fixed step and caps off. Three 15 s PresentMon windows, 896/901/900 intervals, 59.858/60.123/60.131 FPS. Median 60.123, spread 0.45%, median slowest 1% 46.467 FPS, median p99-derived FPS 54.566. One foreground PID and swap chain, DXGI interval and flags both zero. Median of mean time in Present 0.241 ms. Same in-world view before and after. Below historical 2458 (61.671) beyond spread and well below historical 621.01 (791.114). Investigate pacing and repeat before interpreting the near-60 result.

**[O,VFIO]** Immediate repeat in the same foreground Togges instance, same camera and Walk prompt, 880/898/910 positive DXGI intervals, 58.778/59.932/60.750 FPS. Median 59.932, spread 3.29%, slowest 1% mean 39.197 FPS, p99-derived 50.858 FPS. All SyncInterval and PresentFlags fields zero. This wider repeat spread covers the difference in average vs 2458. The larger slow-frame variation warrants investigation. A separate four-second Windows GPU Engine sample after the third window showed graphics node 3 at 98.77/99.93/100.25/99.58 percent for the game PID. Treat as OS busy time, including sampling error, with no direct silicon utilization claim. No new health alerts. Both settings files restored and hashes matched the pre-run versions.

**[D] Registration and 214h.** The composite location in 1400f5d35 uses DWORD +20h split at bit 8 and byte +24h. The ID uses low 16 domain bits, the bus and low slot byte, or the low DWORD of QWORD +70h shifted right 12 for a zero key. Establish upstream slot and +70h meanings before coding. 14010fa70 under the manager lock scans 32 records for a duplicate (17h) or the first vacancy, returning 1ah on exhaustion. It leaves +54h and +68h untouched. 14010e220 visits every non-vacant record. Unlike the port's combined 201h/214h responder, 214h sorts ordinary and excluded IDs separately, moves +54h values alongside ordinary IDs, fills the two ID tails with FFFFFFFFh and preserves the third tail. 215h and 216h at 1402dbf90/1402dc070 validate against ordinary or attached ID lists, respectively. Initial 0000ffffh bypasses list allocation, FFFFFFFFh terminates, unknown IDs return 1fh, temporary allocation failure 51h. No attachment mutation identified in these wrappers. Trace removal, registration metadata, readiness and caller ownership.

**[D] 20809004h provider.** 14088c3f0 uses a 194h-byte PMU RPC (unit 19h function 0) for eligible domains. A conditional override uses unit 0dh function 0ah. 140376d60 checks GPU availability, provider, mode and size, sets a timeout and dispatches through transport method +30h. Some device states return zero without submission. For synchronous calls, translate response status via 14030c840 and convert 2ah to 56h, then account for failures and timing. An alternate branch invokes domain providers with a cache overlay at 140890495. No verified equivalence to generic GSP RM control. Current driver fields bypass these distinctions. Prove the actual GPU +2480h provider's +577h selection before mapping the clock path.

**[O,VFIO] NVAPI discovery.** On 2471 under 26c3a1c, public NvAPI_Initialize via the installed 32.0.16.2101 System32 nvapi64.dll (SHA-256 24b2bd04ad44855a92f541b42970eeb345ecb9bb9a542c8201faa3e165a0403a) returned −2, NVAPI_LIBRARY_NOT_FOUND, in the administrative SSH session. The public error-message query was unavailable. No settings session opened and no setting changed. Compare interactive and stock behavior, package paths, loader and provider selection through REA before treating this as a confirmed KMD difference. No new driver health alert.

**[O,VFIO]** NvAPI_Initialize also returns −2 in the limited interactive test session on 2471. System32 and DriverStore loaders match, as does the implementation version. The active display key points UserModeDriverName and OpenGLDriverName at the original 621.01 UMD directory. No new health alert. Comparing loader selection with stock remains open.

**[D] Identity family continued.** 14010b300 initializes 32 zero records with invalid IDs. +54h stays zero in the inspected registration paths. 1401101e0/0280/04a0 publish readiness and status including recorded failure. 140110760 tears down auxiliary state before clearing ID, +54 and +61..64 but leaves +60/+68 intact until reuse. 21bh reads stored location (the port labels it init status), 279h normalizes two drain bytes. Both return 57h for ordinary missing IDs. The port substitutes inputs or writes zeros. 289h validates a probed ID while 290h really does return zero via 140006210. 215h does not unconditionally overwrite the final DWORD as the port does. 275h needs manager and live UUID providers with raw or formatted output and separate error states. The port's success with no data is unverified. In the PMU search, 1408e77a4 is a stack record and 1405de98f belongs to a configuration array. Neither proves a PMU enable bit was written.

**[O,VFIO,D] NVAPI path localized.** The foreground probe also failed in the guest's interactive session. A CDB trace of the read-only Python probe at loader +8070h and +a2c2h shows System32 nvapi64.dll requesting nvapi64_impl.dll inside the active nvdriver_wddm.inf DriverStore folder. The module is absent. Load result zero, error 126, C0000135h, then public initialization −2. The genuine 621.01 provider is in the separate NVIDIA DriverStore package with SHA-256 46586752524af6075736eb655bb3a1da4030dfa42e6b6872afab400d50f249e7. The UMD paths alone did not resolve this request. No settings session opened or changes made. Do not modify an installed package or commit vendor files.

**[D,V] Local package 2472.** REA on the same nvapi64.dll identifies +6350h package selection via KMT adapter queries 1fh and 30h (subtype 2), with SetupAPI fallback. +a1e0h appends the provider name and +8070h loads it. No directory yields −1. The observed −2 followed a successful path lookup. The installed stock INF places nvapi64_impl.dll and nvapi_impl.dll alongside nvcubins.bin in the package. Before editing, tools/test_package_driver.ps1 failed on the missing x64 implementation even though Inf2Cat succeeded. The opt-in machine-local stage now checks installed loader hashes and validates selected signatures, retains both local implementations in the generated package outside the repository and verifies their hashes. No change to kernel logic. Clean → local → clean restaging passed including INF entries, file list, host path isolation and WDK catalog generation. Verify public NVAPI initialization and DRS access on the installed candidate. No live result inferred.

**[D] Identity detail.** 1402e09b0 can select several +21b4h values even with a single GPU. The peer bit in ID info uses the assigned device membership population, while bit 0 uses qualifying clients or GPU use count. 275h resolves 16 bytes through manager or live provider, raw for flags & 3 equal to 2, otherwise formatting via 140279760. On ordinary success it writes returned bytes at +8 and length at +108h, preserving the rest. 140110980 and 1400fdd70 release auxiliary records, child owners and list allocations on removal. Multiple per-client and board paths remain open.

**[O,VFIO] 2471 identity baseline under 1d71a7e.** Mode 1 exposed 600h, mode 2 empty. Across four fills the live miniport agreed with its model on all 36 supported control replies and root free succeeded. 202h returns flags 3 while 205h returns 1. 214h leaves the first parallel value untouched, visible with fills 5a/a5. Both 275h formats report success without changing any bytes. This yields a length of zero for clear input and an invalid length for both nonzero fills. No UUID payload was logged. 203h omitted on the port because the CPU model lacks the endpoint. The stock probe will include it. These are functional errors despite successful transfer and no health alerts.

**[O,VFIO]** Stock 621.01 boot 20261216-224355 passed all 40 read-only queries and root free with no new health alerts. Both 202h and 205h return flags 1 for GPU 600h. All 214h results zero the first parallel DWORD and preserve later bytes. 203h returns GPU 600h and successful initialization vs model status 56h. 275h returns 16 stable bytes for flags 2 and 41 bytes including the GPU prefix and trailing NUL for flags 0, leaving both tails untouched. Eight UUID results differ, four legacy flags differ, two nonzero-fill parallel DWORDs differ and all four initialization statuses differ. Other tested identity payloads agree, including mode enumeration. Stock NvAPI_Initialize and DRS read both succeeded in the same administrative session. The global and base handles matched, with no explicit VSync value. No setting changed.

**[O,VFIO] Stock clock and presentation diagnostics, separate from scoring.** Cyberpunk 2.51 on boot 20261216-224355, same verified settings as 2471. The first recorder exited after 46 s during a complete run. The second captured 29.977 s but the launcher lost the exit code. Exclude both from scoring. No game failure, event or dump delta. With an owned process handle and a fixed 30 s window starting about 43 s after launch, PresentMon 2.6.1 returned 0 in 30.100 s. All 1,709 observations were DXGI on one chain, interval 0 and flags 512. The 21 concurrent nvidia-smi samples reported P3 ×12, P0 ×8 and P5 ×1, median graphics 2,107 MHz, memory 7,001 MHz, GPU utilization 15% and power 93.90 W. Graphics ranged 1,837–2,932 MHz. A single maximum clock or a static target cannot represent the operating point. This instrumented run averaged 57.569 FPS internally versus 65.689 on the preceding diagnostic. Use separate clean distributions, and compare like providers before attributing a performance gap to clocking.

**[A,D,synthetic] Stock PMU and UUID ownership.** Following the 621.01 GPU selector in the REA image, synthetic HAL 41h selects 140680cc0 at G+320 for roles 0–3. It returns 5dh rows at 140f1bfb0. Row 46h maps f3d722 to descriptor 140f33840 (aaa546) via 140125f48, 140121b00, 140122310 and 140311c20 on the default profile. Constructor 141820ae0 installs the table 140f33408 on M = derived object +8. The +388h slot is a getter at 1406acdf0 returning [M+19b8], not a pointer stored inline at M+388h. GPU UUID callback G+2a8 varies by role. Role 2 selects 1406822d0, which tests [G+2480] and M+e48h and copies 16 bytes from M+e49h on its normal hardware branch. These selections still require live state and data provenance. A fixed UUID or assumed role cannot establish parity.

**[D,synthetic] RM identity regression before implementation.** Executed seven stock endpoints against a synthetic manager, three adapters tested independently, present ID, zero, ordinary missing ID and FFFFFFFFh, three fills. Replaced locking with a checked pair, mocked GPU lookup and flag providers, retained the endpoint instructions, checked canaries and all reply bytes. The 2471 core differs on 168/252. By command, 202h 36, 203h 36, 205h 27, 214h 24, 21bh 27, 279h 18 and 290h zero. Neither zero nor another adapter ID may alias the active GPU. 202h/205h return 1fh on a missing device. 203h returns 1fh on an ordinary miss, 40h for an unready registration and transports the recorded status separately. 21bh/279h return 57h on an ordinary miss. The unused record sentinel is significant. FFFFFFFFh matched a clear vacant slot for 203h, 21bh and 279h, returning 40h or a zero record respectively. The five initial Rust regression groups all failed. The older V2 test supplied zero instead of an enumerated ID. Another grouped unrelated attach, PCI and drain controls with a common input. Replace those incorrect assumptions while preserving valid success coverage. This experiment has no live invalid requests.

**[O,VFIO] First 621.01 timing series on boot 20261216-224355 requires a repeat.** Cyberpunk 2.51 returned 3,479, 4,332 and 4,099 frames at 54.155, 67.435 and 63.805 FPS. The median 1% low was 50.787 FPS. Repeat spread 20.812% exceeds the harness's 10% cutoff. Suppress the ratio. All 58 non-variable fields match, with identical input hash on all three. Run two rewrote only the dynamic resolution-scaling method list index for the same FSR2 value (1 to 2). Verified the one-line difference against the backup and restored the input before run three. Host load varied during the series. No new guest alerts or dumps. No change to tuning or visual settings.

**[A,D] UUID consumers and PMUMON backing.** 1404aace0 dispatches 2080014ah on flags & 38h. Zero uses 1401243a0, 8 uses 140124f50 with index at +0 and other values return 3bh. 275h uses the manager then live cache on failure. The ordinary helper rejects bit 2 with 29h. Flags & 3 equal to 2 select raw. Selectors 0, 1 and 3 use lowercase text in original order via 140279760 and 1400ed270–321. 2080014ah length/data are +8/+c versus +108h/+8 for 275h. The current fallback fabricates an identifier from chip specs, treats 0 as binary and ignores source and selector errors. 275h reports success without writing. The direct GSP route for 2080014ah also needs measurement. The private serializer at +15cbh uses another constant. Verify whether these refer to the same device before sharing providers.

**[D]** 141820d65/d9a makes [D+1938]=M=D+8 and [D+1940]=D. 140bc6df0 initializes the provider via 140bc1190 and registers 140bbfc10. The latter can reach 140bc1860 then 140bc2770 or 140bc1530 to populate collection [D+19c0], distinct from the descriptor [D+19b8]. 140bc63d0 releases the collection before provider resources and descriptor. 140488e20 selects the active entry using the collection's +178h and validates mapping before reading [entry+40h]+300420h. 1408915e0 reads 250 × 24-byte samples plus eight metadata bytes. No evidence yet of a conforming mapping on the port or of the capability table's producer. Do not treat 300420h as an MMIO offset.

**[O,VFIO]** Stock with scheduling enabled passed 16 fresh-heap samples, 33,554,432 words, zero old markers or mismatches, all four 16-frame precision and async combinations, and 4,096 RGBA comparisons (digest e24025c5). The first application KMT-to-CPU comparison differed at 4,578 offsets. This is distinct from a driver-to-driver comparison. Separate public DRS preflight on stock read an absent VSync setting, temporarily set and deleted it in memory and confirmed independent readback remained absent. No saved setting change.

**[O,VFIO] Probe qualification.** A first paired UUID client saw two adapters reporting NVIDIA 10de:2b85 and two successful KMT transfers. Its uniqueness check stopped before any identity controls. Root free succeeded. No alerts. Match the render adapter type mask from the existing comparison harness before selecting by vendor and device ID. This was a test-selection failure with no kernel status errors.

**[O,VFIO] Common identity source confirmed, stock.** Probe d14680ff under d91b4a2 with a single GB202 render adapter selected. The 16 bytes from root 275h with flags 2 occur exactly once in the full 52,728-byte NVDX reply, at +15cbh. All 32 root and subdevice 2080014ah requests agreed across four fills. Both return the same 16 bytes at selector 2. Selectors 0, 1 and 3 all returned the same 41-byte lowercase ASCII representation of those bytes in original order, including prefix and terminator. Header and tail preservation passed. Device and subdevice allocation, root cleanup and health checks passed. No identifier bytes persisted in this test. This confirms the three consumers need one adapter-owned identity.

**[A,D] R620 initialization candidate for the missing identity.** The jump table at 1401b44a0 sends tag 2002h to 1401b4170. It checks context, byte element type and count ≤100h, then copies that many bytes into the response destination +ch, capacity 100h. The role 1 UUID provider 14067a750 uses 140124580(G) = [G+2308h]+69f70h and reads the first 16 bytes at +ch. 1401b53b8 clears 650h bytes there. The port parses the name but skips tag 2002h. The descriptor flow, role selection, live tag validity and response extent need confirmation. Role 2's PMU path remains separate.

**[D,synthetic] R620 tag 2002h, differential before implementation.** 1401b9dad calls 140124580, clears exactly 650h bytes, supplies the object and destination to 14064a0e0 with byte length shifted right three, checks callback status before marking success. Emulating that walker, 1401b35a0 and provider 14067a750 with synthetic descriptors and memory helpers yielded 288 differences in 337 streams vs the current decoder and no identity provider. 237 descriptor errors (1fh), 26 truncated records (5bh), 51 nonzero identities and 23 unavailable (40h). Short byte arrays replace their prefix only, including on repeated tags. The prior live caller discards decoder errors. These counts are synthetic, and do not establish what the installed firmware returned.

**[O,VFIO] Second fresh Cyberpunk control.** Three clean runs gave 60.412, 68.421 and 68.943 FPS, 3,884, 4,401 and 4,430 frames. Median 68.421 FPS, median 1% low 38.956, spread 12.468%. The harness rejected the ratio again. Unrelated host activity resumed during measurement. The initial Goose session expired at its launcher limit during a connection gap. No timings, crash, dump or new alerts. Verified the global DRS setting returned to absent before the repeat.

**[D,synthetic] UUID payload differential before implementation.** Stock root 275h and subdevice 2080014ah were run on a synthetic client, GPU, cache and manager with tracked temporary storage. Four input IDs, three fills, manager ready and unavailable, and flags 0–63 except the distinct indexed 2080014ah path. All 2,880 cases disagreed with the old CPU fallback on status or output bytes. Stock yielded 288 successes, 288 status 29h, 1,152 status 3bh and 1,152 status 57h. Output guards stayed intact and all storage was released. The test exercises the local fallback only, not the current 2471 GSP route.

**[A,D] R620 role and initialization response.** 14010d140, 140109370 and 141761590 feed argument eight to 141792850 and 1402cadc0. The ordinary path selects encoded role 0 for register 4 bits 17:16 = 2 or, only for value 1, register 8f020h bits 13:12 zero. Otherwise firmware preparation and register a00h bits 29:24 ≥16h select role 1, else 2. Prepared state comes from 1400f5d06/1400f5ed2. Some descriptor modes bypass this path. 14067a750 under role 1 reads the first 16 bytes of the 256-byte field at [G+2308h]+69f7ch and returns 40h for all zero. Role 2's separate PMU source must not be assumed for a GSP boot. Recheck physical selection on this GPU.

14064a0e0 expands kinds 1/2 into scalar callbacks without changing the 12-bit scope or wrapping the tag at 16 bits. Empty sequences produce no callbacks, while empty single-tag arrays still validate. Kinds 4/5 with count 1 can encode valid scalars. Truncated payloads fail with 5bh, unknown kinds 24h. Recognized type, count or scope errors stop with context status 1fh. Unknown tags continue. The current port ignores the scope, expanded tag overflow, singleton arrays and callback errors and can publish readiness after failure. Tag 2002h has a 256-byte limit. 2000h/2001h require nonempty data with 64-byte destinations, 2003h through 2008h accept at most 9, 5, 5, 5, 2 and 6 bytes respectively. Follow the rest of the descriptor table before gating readiness.

**[Synthetic] CPU identity changes in progress.** With a single registered adapter and synthetic firmware UUID, reran the same stock PE vs Rust comparisons. Adapter status and payload differences fell from 168/252 to zero. UUID results fell from 2,880/2,880 to zero. All five identity integration groups and 49 host miniport tests passed. These results cover the single-adapter, ordinary UUID branch and a synthetic initialization outcome. They do not cover indexed providers, registration lifecycle on VFIO or live tag decoding.

**[A/D] PMU capability and command ownership.** Guest REA on 621.01 confirms the full default initializer at 140bd9ad0 sets M+4d6, +4dc, +51a and +577 to one. Later overrides and GSP role selection still matter. The PMUMON address at 140488e20 depends on +4dc and the collection at M+19b8. The 250 records and metadata require 1778h bytes. Controller states 3/9 enter 5/ah through 140bc3a40. Calls at 140bc3d79, 140bc3f53 and 140bc4080 send 34h-byte commands (020fh header, operations 0/2/1) via 140376d60. Operation 2 consumes 32 bytes accumulated via 140c49170. The port has no proven matching producer, transaction or teardown. Trace the endpoint and role-1 path before accepting any physical power claim.

**[Stock VFIO] D3D11 VSync override probe.** Goose opening path on MTT 1080p60, one foreground Untitled.exe DXGI chain across three 15 s windows, with NVAPI global VSync forced off. All 4,912 calls still requested interval 1, flags 0. Median 109.235 presents/s, slowest 1% 62.950/s, spread 0.387%, mean Present API time 7.610 ms (median across windows). Post-run P5, 810 MHz memory. Verified in-world movement and recovered the original absent DRS setting. No new health alerts. Compare the default profile separately. Presentation rate above refresh alone does not establish uncapped rendering or displayed frames.

**[Stock VFIO] Default-profile control.** Same opening path, client dimensions, three windows and foreground guard after restoring DRS. All 2,695 presents requested interval 1 with flags 0 on one DXGI chain. Median 59.994 presents/s, slowest 1% 51.111/s, spread 0.015%, API time 11.746 ms. P8 and 405 MHz memory observed after the run. The off override breaks the refresh-rate plateau on this stock path without changing application arguments. Preserve both conditions for the candidate. The custom package still needs proof that DRS initialization, reads and overrides take effect.

**[A/D] R620 callback matrix.** The two tables and explicit branches of 1401b35a0 recognize 47 tags. Rust projected eight fields without validating the full callback contract. Tag 10h bounds the six indexed fields to the current count (at most 16). Shrinking the count leaves prior slots in place. Tags 1040h and 1100h accept arrays. The latter accumulates translated bits for successive selectors via 1402d1a30. 1400ed480 forcibly terminates 2000h and 2001h even when input lacks NUL. Tag 1050h writes G+45f8 outside the cleared config. 210h invokes 140124b00 and 1402fe6a0 with writes to resolved object +6a8 and +bb8 and two callback sequences. Track those effects separately from the static buffer and retain their order, including before a subsequent error. No proof yet of external object equivalence in the port.

**[A/D] PMU transport refinement.** Request +10h holds the operation. Only operation 2 sets +0 to 2 and supplies the 32-byte aggregate at +14h. The 140376d60 transport initializes +4/+c and checks response byte +5 on successful mode zero dispatch. Some paths skip submission, including selected G flags. A non-null request, length at most 7f0h and consistency of the auxiliary pointer and mode are necessary but insufficient. The 140bc3a40 loop retains the first error across cleanup. The 32 bytes are assembled from eligible members at D+1988. Neither this payload nor the ring proves any individual sensor units. Resolve T virtual +30 and member virtual +70.

**[Synthetic] Full decoder baseline before implementation.** Exercised the 621.01 PE walker and destination callback for all 47 tags, unknown tags, 12-bit scope, kind, count and length boundaries, ordering and repeated values. Out of 10,870 messages stock accepted 4,254 and returned 1fh for 5,761, 24h for 570 and 5bh for 285. Rust disagreed on all 5,761 callback rejections. The emulator records calls to the external 210h resolver and setter, with a synthetic resolver target. It executes string termination, bit mapping and all local writes, compares guards on both sides of the 650h-byte destination and models bounded memcpy. It does not execute the external object's callbacks.

**[Stock VFIO] Repeatability limits.** Fresh 621.01 Togges controls on the same D3D12 chain (interval 0, flags 0) diverged between series. Median 464.657 then 129.032 FPS with the host at 1% idle in the latter. The second Cyberpunk series still exceeded the 10% limit. See [settings, repeated timings and exclusions](perf/optimization_status.md#2026-12-17--repeat-controls-before-2472). Both games exited and the recorded Togges config hashes matched after restoration. No new health alerts.

**[Synthetic] R620 initialization rerun.** The new resident decoder produced zero differences over 10,870 descriptors and streams in the full matrix. Compared return status, all 650h destination bytes, final G+45f8 and each 210h setter argument. A separate 337-case matrix comparing the 16-byte consumer, untouched output on failure and returned status also matched. All three initial Rust regression groups and 49 miniport tests passed on the host. This does not cover implementation of external callbacks or the Windows session integration.

**[A/D] External tag effects and telemetry.** Consumers at 14019e9e7, 14019f5c7 and 1401a016a treat 1050h as bytes per sizing unit. No fixed value is justified. On the F81 path the provider for 210h is a transport object at [S+9b8]. Its initialization at 1401b51f0 precedes parsing. The calls on P+38 and P+9a0 use a vector fetched twice, followed by callbacks at P+6a0 and P+bb0. Teardown releases P before the resource at S+9b0. A singleton assignment would omit active transport reconfiguration. Independently, PMU command statistics for 0fh/02h at [T+f8]+d0 are updated at 1403771d0. That function gives incoming failure precedence. The 1406f5690 mapping request covers 1778h bytes consumed via 1408915e0. No direct sensor mapping proven yet.

**[Stock VFIO] Session and Steam controls.** A change of interactive session interrupted the third stock Cyberpunk series before a complete guarded result. The aborted trial is excluded. Boot health showed no new dumps, display events or compositor failures. A session-specific guard now checks the active unlocked console, owner and process, refusing a remote display. The signed-in account on primary MTT1337 at 1920×1080 reached Wobbly Life offline. A separate test world and unused fourth character slot preserved the original world. Selected native VSync Off, retaining Ultra, CTAA and the existing effect settings. In the street scene all 7,271 DXGI presents on a single chain reported interval zero and flags 512, 157.392 FPS median over three windows, slowest 1% 109.066 FPS. The character shifted in traffic, requiring a more stationary control before comparison. Verified standing, jumping and moving to the sidewalk.

**[V] Wrong dispatch despite a local handler.** The new 2080014ah R620 dispatch test fails in forwards_flat. Both user escape encodings can bypass the host identity path, and the native admin path uses the same predicate. The existing admin comment also calls 2080014ah a RUSD probe. The verified operation reads the GPU identifier using 1404aace0 and the owner/provider path, including cached data. The new full PCI domain and registration-status lifecycle test passed. Subdevice forwarding must be fixed in the shared predicate alongside integration of the proven provider.

**[Stock VFIO] Stationary Wobbly Life control.** Three series at the [same sidewalk position](assets/wobbly-62101.png) on MTT1337, interval zero and flags 512. Median 161.416, 157.930 and 167.794 FPS. Exclude the middle series (10.291% spread). Retain lighting and time of day as comparison variables. Post-window telemetry was predominantly P3 at 7001 MHz memory and 15–17% reported GPU activity. In-game VSync restored to On. Four changed screen values restored, all 16 checked. No new kernel or compositor alert.

**[A/D] PMU virtual dispatch and transport correlation.** At 14031118a, M+59d selects 141826c10 or 141826840. Both publish O+8 at O+9c8 then M+1050. Vtable +30 resolves via 1406fc3f0 to 140bdef00 (nonzero), or 1406fc3b0 to 140bcdec0 (zero), subtracting eight from the interface pointer. Role alone does not determine this byte. The 1408915e0 telemetry reader treats +301b90/+301b94 as producer index and sequence, with latest vs accumulated modes, wraparound, overrun and generation tracking. The port has no established matching sensor provider.

**[A/D] GSP versions and request matching.** 140648b20 allocates bc0h bytes and calls 1402fe6a0 with 300b0000h before the 210h override. The 1401b9f98 path correlates RPC function and sequence at +c/+18 or the other message form's masked low 24-bit command and DWORD at +8. 1401b9510 rejects reentrancy with 40h and waits on 1401b2500, treating 10005h specially. The port's init loop accepts the command ID without this full predicate. Verify masks, response size, event ordering, timer and recovery before changing the queue.

**[VFIO failure] 2472 live PnP, stop and diagnose.** On 8ef090711833d03a0adbef2ad27edfbbe37b75b7, with the validated signed 2471 kernel in 2472 (05894E9F516AFB905E219055C2CD6F8828C0BF8DC95239F9850D1938E8F05DAB), PnP reported success and no reboot required. Guest boot 20261216-224355 had a signed-in console and an inactive disconnected session. Steam shut down before the change. Before any candidate workload, WATCHDOG at guest 00:23:45 and again 00:24:00 produced two 141h live dumps. Health gate aborted. Windows then bugchecked 116h, fourth argument dh, and restarted automatically into 20261217-002410. KD attributed all three to nvdriver_wddm+1b160. This is an owner address, insufficient to identify a faulting instruction. No candidate measurements or cross-boot comparisons accepted. Retained the two live dumps, crash minidump, event timeline and post-boot log locally. Investigate engine timeout, reset escalation and adapter startup. No blind retry, forced reset or stock rebind.

**[VFIO/D] 2472 diagnostic attribution.** Mapped the exact signed image in all three dumps. RVA 1b160 is the entry of CollectDbgInfo (time sample, bounds check, NVCD header and C0000001h), not the PE entry (1000h) or a sampled faulting instruction. KD [.enumtag for 141h](https://learn.microsoft.com/en-us/windows-hardware/drivers/debugger/bug-check-0x141---video-engine-timeout-detected) recovered TDR sections of 23,485 / 23,517 / 160,363 bytes. Each contains only 20 nonzero-prefix bytes in the driver-specific section (signature and GUID, no progress records). The port's 28-byte initialization leaves the length and checksum zero. The stock diagnostic body and finalization are still missing. The pre-crash record cannot be reconstructed from the post-boot log. Comparing the TDR headers, five records appear between watchdogs, spaced 28h apart with a repeated 2 and consecutive 2ch..30h values. Establish the Windows field meanings before interpreting these as an engine or fences.

**[VFIO/D] Cause of the 116h escalation.** Guest KD with matching public symbols resolves TdrIsRecoveryRequired+1d3 to the call site immediately following TdrHistoryIsLimitExhausted on the **global** recovery history with argument 4 = dh. Stage1 snapshots g_TdrHistory (a18h bytes), distinct from the per-engine history also updated in VidSchiResetEngine. The second 141h and the bugcheck both carry five preceding global recoveries (reason 9, ordinal 2, values 44–48). VidSchiReportHwHang obtains ordinal from node +4 and the value from node +60h, and stores them at recovery context +38h/+40h. Final failure has 2 and 49. The first 141h has ordinal 0, no global history. Investigate the node change and identify +60h precisely. Two live dump files undercount recovery attempts. No evidence the last adapter reset itself returned an error, and increasing timeout thresholds would conceal the failure.

**[A/D] Y11–15 · separate acknowledgement required.** On 621.01, 140e2d4d6..dd publishes all 32 request bits and sets an independent pending byte at +3754 for the node × 8 + engine. Both synchronized ResetEngine callbacks acknowledge +384c into +3c2c and clear +3754/+bb8. The port reserves zero for absence, publishes the engine separately, clears the request before synchronization succeeds, and advances completed and preempted counters together on reset. These can lose or misclassify work. Test acceptance of zero, acknowledgement, reset failures and queued submit/preempt order separately from this crash.

**[VFIO/D] Y13 / C10 · localized 2472 progress failure.** Matched the WDLOG records in the standard TDR tag to the guest's symbolized WDDM calls. VidSchiResetEngine+5d logs node fields +a8, +40 and +60. The ResetEngineStart TraceLogging metadata and argument order identify these as the last submission sent to the driver, hardware-completed fence as reported to Windows and scheduler-processed fence. First 141h on node 0 has (1,0,0). Second on node 2 has (49,48,48). The associated same-thread ADAPTER_RENDER::DdiSubmitCommandVirtual+18a/+1bd records show SUCCESS, nonnull context, GPUVA 400000h, 84 bytes, nonnull private pointer, private size 0, fence 49, node 2, flags 1 (paging). A different thread has a node 3 submission of 4096 bytes with 304 private bytes and fence 26. Next after the second reset log, DdiPreemptCommand+1c6 records status 0, flags 0, preemption ID 6. This identifies an accepted paging submission missing from completion at timeout. It does not prove that its bytes reached the card or that 6 was the original outstanding request. Reproduce the 84-byte case with the paging producer, channel, shared queue, reset lifetime and acknowledgement under test. Under no circumstances treat an aborted fence as GPU completion.

**[D] Y11 · two completion predicates.** 140e2e4c0 uses +26dc for the last completed submission, conditionally replacing it only for a wrapping-later +70 result. +137c is the ring cursor. The synchronized 140e2e7c0 requires an empty tracked interval, pending, mapped preemption ID equal to requested and a wrapping-positive delta from acknowledged. The 140e25810 poller uses unsigned greater-than instead. The first allows progress deltas up through 31 and the second through 32. Their activity results differ. Both keep request, acknowledgement and completion separate. The port's single ID and two counters cannot represent this history.

**[D] C01 / Y13–15 · shared queue survives recovery.** The port leaves the head on a missing channel, missing stream, readiness failure, missing mapping in stage_group or unavailable GSP lock. DestroyContext drops the hardware channel and paging batches but leaves accepted queue slots undisposed. Engine and adapter reset do not reconcile these slots, their node counts, or sequence ownership. A permanently unserviceable head can block unrelated paging traffic. This is a source-level failure path. The dumps do not reveal whether the 2472 queue had such a head. Compare with 140e39310 (dispatch failure consumes), 140e40f10 (separate tracked sequence, flag 400h veto) and 140e40b20 (independent flush cursor). Consumption alone is not completion.

**[D] Y11 · interrupt and publication ownership.** 140e260e0 calls +80 then sets +4aa8, 140e25130 calls +30 and 140e25ed0 clears that marker before +88. 140e2da90 emits two ordered GPU semaphore operations on its selected path, one with the tracking sequence and one with the preemption ID. The port has a single completion semaphore per channel plus a software request. Trace the actual selector before porting any mapped writes.

**[E/V] Y11 reproducer, before implementation.** Against the real 2472 miniport callback body with synthetic synchronization, NotifyInterrupt and QueueDpc, lane (2,0) with no submissions and preemption inputs [0,1,1,0,2,2] emits six type-2 packets. The isolated 621.01 synchronized callback 140e2e7c0 → 140e2e4c0 with matching observations emits only IDs [1,2], each followed by QueueDpc, preserving completed DMA 0. Tested 2,912 synthetic completion predicates and payloads and 2,048 admissions in the stock workers offline (512 full, 1,152 deferred). External services, IRQL, hardware observation and interface boundaries are test fixtures. The physical generation of the observation remains separate. The per-driver static state also lacks adapter ownership.

**[D] C09b / Y11 · conditional paths.** A negative root dispatch sets context +234 bit 2 and invokes +98(0). The submit reconstruction path tests the bit at 140e3c2ba. A special paging path can bypass it. The guest WDLOG pair reports +20 (private capacity) but omits +24 (used length), so the exact branch remains unknown. 140e2d5c0 can select the 140e2da90 emitter, +c8 service or deferred records (140e36a80). The +7f08 queue contains 32 records of stride 38h, separate from both adapter FIFO and per-engine ring. 140e405c0 updates +26dc from record +30 unless flags 18h suppress ordinary completion. 140e400c0 is a different IRQL 2 cleanup phase.

**[D] C01 · first real channel rejection.** 140e3ac90 (+20 in the dispatcher) at 140e3ad43–ae1b handles a missing channel or a failed conditional context check by setting record flags 10h, clearing private pointer +f8 and returning C00000E8h before lock-side insertion. The deferred consumer 140e393cd still advances. Immediate and later submission failures use a different rollback. A stale record at 140e3af85 has yet another outcome, increments +bb8, clears channel +18 and publishes +1dc, then schedules deferred reconciliation. A failed 140e576b0 after registration uses C000000Dh and flags 18h. The port treats failed routes as indefinite retries or, on legacy submission, may report completion without dispatch. Separate the accepted tracking record, FIFO slot and hardware-produced progress.

**[E/V] Y11 · acknowledgement worker.** Stock differential 2,912/2,912 matched after implementing the synchronized predicate including exact callback fields and state effects. Confirmed all 336 published packets and 2,576 suppressed cases. No live GPU claim. The callback regression now reports only IDs 1 and 2 and passes with 49 other host tests. Mapped producer and hardware command launch remain open.

**[V] Y11 · scoped miniport verification.** Replaced shared request, queue count, submission, reported completion and abort arrays with adapter-owned lanes indexed by node × 8 + engine. The synchronized callback rechecks the lane, retains pending state if entry fails and separates preemption acknowledgement from reported DMA progress. Tested failed synchronization followed by another submission, a distinct engine, separate adapters, DPC count, ID wrap and partial progress. Windows and host miniport tests 52/52. Guest validate_all.ps1 passed 6/6 with 824-byte maximum kernel frame. These tests establish the acknowledgement boundary. No live load. The production eligibility check still uses DMA-buffer drainage. The port lacks the verified mapped acknowledgement producer, complete reset and tracking, and allocator/channel recovery. This does not clear the 2472 failure.

**[D] C01 / C16 · independent lifetimes and sizes.** 1419a85f0 reads BuffersInFlight and dmaTrackingDataArraySize into +7d0 and +7d4 with opposing bounds relative to 1413b9618. 1419a8a40 allocates per-lane capacity × 1e8h bytes and fills +7d8 from 140e36b40. A special-node selector can raise the size to 64. The port has no corresponding array, only adapter slots and transient channel state. 140e36a80 appends three kinds of deferred record under the +7f08 object's lock. 1419639b0 stops that worker separately. 140e52980 and 140e530c0 change channel +918 through launch, wait and recovery states. 140e0fda0 and 140e101e0 have additional token and reference cleanup. A successful DestroyContext does not prove that accepted commands have drained. Investigate queue, record, resource lifetime and actual hardware quiescence independently.

**[A/D/E/V] C01 / Y11 · accepted work on a missing channel.** Emulated 140e39310 including the 140e3ac90 failure path across 4,608 dispatch fixtures (raw DWORD counter wrap, tags, gates, missing dispatcher, channel or failed context validation). In the three-entry example starting at 495 the consumer advances to 498, records two C00000E8 results with flag 10h and cleared private pointer, and dispatches the middle preemption. In the real port's pre-change poller slice with synthetic channels absent, an earlier fill on node 0 followed by an 84-byte fill on node 2 at fence 49 left the head at 0 of 2 after the lock became available. Submission succeeded and the reported fences stayed at 0 and 48. Only the second submission shape is dump-derived. Prior submission contents and channel state are synthetic. The 140e405c0 and 140e400c0 workers separately suppress successful DMA accounting for flags 18h. A later successful record can advance progress past the failure.

**[A/D/E] 621.01 capacity and deferred worker.** 1461e596b initializes the common limit to 32 and 1461e47ff..4857 caps it at 32. In-flight limit is at most that value, tracking depth defaults to it and can be raised through 128. 1461e5b79 enables the selected-node minimum of 64. Verified 144 synthetic E36B40 cases. Separate adapter FIFO uses 496 slots, and the raw counter comparison alone does not protect storage from overwrite. 140e36330 services the 32 deferred records. It skips blocked entries and revisits compacted storage, awaiting wrapping progress at descriptor 508h. For modes 0/1 a matching 508h value can write 52ch before the optional F00Dh gate on 520h. Mode 0 can advance 508h only on a matching sequence. Mode 2 writes the requested preemption ID to 514h after progress and gate eligibility. This CPU write is distinct from overwriting a channel's GPU completion semaphore on timeout. Port lacks these ownership and gating distinctions.

**[D] C01 / C16 · construction and partial publication.** 1418a3ea4 and 1418a4877 initialize both dispatch counters and exactly 496 × 70h bytes. 1419a8ad9..8b51 uses +ef8 as the inner count, with lane 8 × node + inner. The depth exception follows a selected engine ordinal, whose GB202 ordinal is still open. 140e2ff30 reserves at least two entries, samples GET and advances software PUT. 140e306c0 can publish intermediate ranges during construction. 140e38847..3891c can return C000000D after earlier enqueues. The 140e58bd0 path can flush pending work on its error tail. The port's single Boolean success/absence does not describe the lifetime of a partial submit. The 84-byte size alone cannot distinguish the stock representation, the private bounds predicate at 140e381bd or hardware publication. Do not automatically retry a partially issued buffer.

**[E/V] C01 / Y11 · two related failures before the fix.** Under synthetic callbacks c8688c6 legacy SubmitCommand accepted an 84-byte request with no matching channel, returned zero and emitted a spurious type 1 fence 1. With virtual paging work blocked on node 0 it also emitted a type 2 ID 7 for an otherwise idle node 2 before consuming the older adapter work. This contradicts the dispatch ordering at 140e2d410..5ae and the missing-channel rejection at 140e3ad43. Windows returning success at a wrapper boundary does not authorize either interrupt. The two regressions failed on the unmodified handlers. Rust decisions independently matched 2,912 synchronized observations (336 notifications), 2,048 preemption admissions, 4,608 worker combinations and 144 tracking-depth fixtures against isolated stock machine code. No hardware was involved.

**[D] C01 / C16 · selection and publication.** 141951050 exports topology +3058 at driver caps +48, node count at +4c and WDDM version at +150. The port hardcodes its paging node in both caps paths. 141944d00 tests capability 19h, prefers role 1dh and falls back to the first descriptor of type 0bh..10h or 1dh. 1418c1b63..b78 sets both +ef4 and +ef8 to 1 initially. The former bounds context enumeration, the latter bounds tracking. Physical CE assignment is still unverified. In 140e30130 a changed construction cursor can select either 140e2fe60 (fenced publication) or 140e301a0 (construction only). 140e30350 also has a force option. 140e4d6fb can publish before consistency checks, 140e4d823 can be gated by capability bits 19 and 25. A software cursor alone is insufficient evidence for DMA notification. Stock handles secondary route failures on distinct branches, so do not translate every transient readiness failure to a terminal missing-channel status.

**[D] C01 / C16 · registration and fallback stream.** 1419402a0 examines 0bh, 0ch and 0dh in order and tests the first in-range source before filtering. An ineligible first match prevents a preferred clone even with a later eligible source. With capability 32h and a clear 02080000h mask, 141940429 saves the old count in +2e8c, marks the new descriptor and increments count. Other optional roles follow. 1418b4db9 calls 141944d00 on the constructed inventory. Port has no equivalent clone selection. 140e4d120 and 140e4d860 share the sum + reservation + 2 check but the fallback adds twice max(span count, (sum + 7feh)/7ffh) + 2, splits at 7ffh and pads. 140e30bf0 resamples GET under pressure. The port's single group_ready predicate and ring formula do not capture that selector or padding. Progress mapping at 140dfb7d0 uses +ef8 × index + subindex through 140dfba30. Trace descriptors before considering any CPU write.

**[V] C01 / Y11 · first adapter replay.** 55/55 host miniport tests now pass, including the three regressions above. The 84-byte fixtures discharge both failed heads without a DMA packet, the legacy wrapper does not self-complete and the cross-node preemption waits for the earlier dispatch before emitting one type 2 packet. No live execution. The temporary replay of the original poller body has been removed. Tests now invoke the production consumer.

**[D/E/V] C01 / Y11 · fourth regression and deeper ownership.** Replayed c8688c6 legacy SubmitCommand with a channel marked ready but lacking storage, using synthetic callbacks. Its submit_async_ex returned true and a type 1 fence 1 interrupt was delivered without a PUT. A ready bit alone is insufficient. 140dfb7d0 → 140dfba30 computes a DWORD index from base, flattened engine and stride / 4, with wrapping arithmetic. 140e2dcb3 and 140e54723 use channel +1a0 as GPU base. 140e36ac9 copies separate CPU pointers into deferred records. The port has no proven CPU alias or storage lifetime corresponding to this layout. 140e36878 can discard pending records on disable after prior writes.

**[D] C16 · inventory source.** 141940920 scans 149 templates at 141396610, filters capability masks and enabled engines, and builds both role and engine lookup tables. The CE remap at 141942bd0 enumerates enabled bits 09h..12h and 34h..3dh excluding two reserved IDs before mapping the first three positions to 0bh..0dh. The port's fixed five nodes omit the stock filters, 31/20 bounds and pruning. No fixed ordinal follows from this alone.

**[E/V] C01 / Y11 · scoped queue verification.** Shared adapter FIFO now orders deferred preemption and submission, checks occupancy before private-slice consumption and uses 496 slots with explicit rollover collision protection. Per-lane records survive slot release and prevent a missing channel, missing ring or a fence gap from authorizing completion. Reported progress must equal an observed record at synchronization. Direct submission checks ring readiness, the poller holds a busy head, and withdrawal prevents reuse of a previous context's work. Host and Windows release miniport tests passed 61/61, including a resampled synchronization failure, wrap, superseded requests and four red-to-green cases. Host workspace tests and clippy passed. Isolated 621.01 comparisons repeated with 0 differences on the same 9,712 decisions and effects. Windows validate_all.ps1 passed 6/6, max kernel frame 856 bytes.

The storage ceiling is 128 records per lane, separate from the stock configuration and the verified 32/64 sizing calculation. Additional overwrite protection is a local storage invariant. The port still uses its passive poller, has no +ba8 policy service or independently mapped preemption producer, and cannot infer quiescence from a withdrawn, previously issued record. Secondary route, partial launch, power/removal gates and both recovery paths remain open. This does not attribute or clear the live 2472 timeout.

**[D] C16 / query 15 · PhysicalAdapterCaps.** 1419525c8..69a exports count and paging ordinal from the same providers as DriverCaps. The physical handle comes from a per-adapter object. Flags at +10 are updated in place, clearing bit 0 and setting bit 1. WDDM ≥ 2100h sets bit 2. If byte 1413f432e is also 1, bit 3 and the DWORD at +14 are written from the second node ordinal. The port clears the entire output, overwrites flags with 0eh and always leaves +14 zero. Trace that global, version, physical handle and WDK layout, then compare multiple prefills before editing. 141943d40 and 141940750 also append roles under capability and policy gates absent in the port.

**[D/V] PhysicalAdapterCaps flag identity.** The [WDK layout](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/ns-d3dkmddi-_dxgk_physicaladaptercaps) identifies bit 3 as VPRPagingContextRequired and +14 as VPRPagingNode. The existing MultiEngineAware comment was wrong. The startup descriptor at 1461e3da0..3db5 links UTF-16 WDDMv21EnableVprPagingContext to 1413f432e. The DWORD 1 at row +10 is an access width. The service and display-class registry searches on the current guest found no named value, which by itself does not establish a loaded stock value.

**[D] Y11–13 · independent mappings.** 140dfb6d0 resolves the 514h preemption slot using +ef4, whereas 140dfb7d0 uses +ef8 for the 508h sequence. 140e36b80 writes F00Dh or FEEDh on the inhibited/allowed paths, executes a store fence and on inhibition invokes 140e36a40 after releasing the lock. 140e531cf..53276 rejects stale or suppressed state and can produce C000022Dh for reached progress. 140e535a9..535ef tests modular deltas of the two sequence words before setting channel state 2, flags 20ch and a STOP marker. Deferred mode 2 can still queue at 140e53e6c. None licenses a CPU write to the port's generic completion word.

**[D/E/V] Query 15 · independent red control.** With no override and a zero buffer, case 15 in stock 141951fd0 produced flags 6 at WDDM 2600h. The unmodified callback in 09dcb20 produced 0eh. Synthetic case execution covered 2,400 results with variable caller bytes, interface versions, VPR selector, handles, counts and ordinals. 1461e4699..4776 selects the store width. The one-byte row consumes the low byte of a successful DWORD lookup, and only exactly 1 enables VPR emission. A failed lookup leaves the existing byte. These are comparisons against an isolated query with synthetic topology, not an observed Windows stock flag value.

**[D/E] Y13 · synchronized reset, before porting.** Exercised 3,616 cases in 140e36d00 and 4,896 in 140e37340 with synthetic records, virtual services, mapped state and IRQL. Both reject 1,452 cases with C00000BB and leave the output sentinel intact. With cached fence 48 and three sequential records 49–51, an eligible first record plus bypass of the adapter restriction and false +e8 yields 49 in the first worker and 48 in the second. The second still marks all three records aborted, advances the cleanup cursor to the latest submission and leaves the processing cursor unchanged. With +e8 true and +f0 false both return 49. Missing +1b0 without flag 10h fails preflight. First eligible +100 zero sets callback +34 independently, which can turn a true callback into C0000001 afterward. Negative synchronize status normalizes to C0000001, a false operation supplies its own stored status. The port reports a maximum without those checks or dispatch. These outcomes say nothing about a hardware reset being complete.

**[D] C16 configuration owner.** 1461e56a1 clears the image state, 1461e5bd6 writes 01000100h at 1413f432c, explicitly clearing 1413f432e before the optional override. 1461e56f4 obtains OS major and build. 14195ae90 uses driver Parameters above build 17048 with selector zero. Fallback to the DriverEntry path is suppressed by 140e0dcb0 for major ≥10 and build ≥25850. 141959a60 accepts raw data of type 4 or 5, or type 3 of length 4. Test precedence, invalid values and handle cleanup. The port lacks that read path.

**[D] Y13 · group recovery.** 141963e00 tests reset history and does not wait for quiescence. 140e51f00 collects distinct matching peers under the owner lock. 140e55700 can bypass control for a missing selected channel or a clear channel bit, propagate prior group state or require each member's +8d8. The selected RM control 906f0102h at 1418c5c45 runs after synchronized record handling, outside the node lock. The recovery loop can make four attempts separated by relative 5 ms delays. No proven physical idle barrier follows from that fact. 140e3a411/4f6/a91f and 140e3ae8e are concrete writers of the two preflight fields to follow. The port lacks the corresponding group and history gates.

**[A/D] C01 / Y13 · preflight provenance.** 140e3a40a..411 clears the two timestamp fields. 140e3ab22 samples +1a8 only on deferred admission. 140e3ae8e samples +1b0 after channel checks and lock acquisition, before submission. Both read import 140e5d018, independently verified as KeQueryPerformanceCounter. A positive sample establishes entry to dispatch, not a PUT. An early rejected record retains the sequence, enqueue sample and private classification, sets 10h and clears the private pointer without an issue sample or +1dc publication. 140e3a4f6 copies private DWORD zero into record +100. 140e3a91f uses 6 when the pointer is absent. 140e3b445 handles a paging-associated zero explicitly. The port must preserve the classification even if the original private block is released. A zero size in the 2472 WDLOG does not establish this value.

**[D] Y13 · control request and history.** 1418c5b90 → 140e33d20 sends client +b4, object +120 and 906f0102h, flags 0, 16 bytes, initial status 56h. Parameters are selected descriptor +20, the per-engine provider's +f00 and two zero DWORDs. 140e5a140 caps distinct peers at 32. 141963e00 can reject a short history of frequent resets before control. These steps are missing. Determine exact transport and engine identity, including the source of +f00. A successful control status is insufficient evidence that all prior GPU accesses stopped.

**[D/E/V] Query 15 · scoped verification.** The DriverEntry setting reader now observes build-specific precedence, raw DWORD types and byte truncation. The adapter reuses the same paging selection as DriverCaps. The writer preserves unrelated bits, padding, optional fields and the caller's tail. 2,400/2,400 synthetic case-15 buffer comparisons and 10,080/10,080 setting selections, opens, queries and closes agreed with isolated stock code. Of the latter, 2,280 selected byte 1. Windows and host release miniport tests 64/64, including Windows binding fixtures with a short binary value followed by a valid type 5 value. Host workspace tests and clippy passed. Guest validation 6/6, maximum stack frame 856 bytes.

Both target Windows baselines export the registry routine. The port checks input membership, output bounds and short reads before access, even when stock only diagnoses a condition. A short type 4 or 5 cannot supply four bytes safely. The registry reader uses the installed miniport's own service and Parameters keys. It does not import settings from an inactive driver. The physical selection still uses this port's single-member topology, and node inventory equivalence remains open. No signed load, physical registry trace or new gameplay result. The changed contract requires a fresh guest comparison, including the number of paging contexts and which context consumes each batch.

**[E/V] Y13–15 · three failing controls at 7a74432.** Real port callbacks with synthetic hardware state. A queued, unissued 84-byte paging fill (fence 49, previous 48) returned success from ResetEngine, overwrote the last-aborted sentinel with 49, advanced reported completion to 49 and discarded preemption ID 6. Both stock workers reject the absent issue sample without flag 10h before any of these changes. In a separate fixture with submitted 51 and observed 48, the engine reset changed the GPU semaphore, channel observation and lane completion to 51. Adapter reset changed the same semaphore and channel observation to 51. Neither test supplied a device write. Do not use these as proof of a specific live failure timeline.

**[A/D] Y13 · concrete method providers.** Constructor 1419a81e0 references 140e9fcb0, the table containing the verified +20, +28, +38 and +40 methods. The +60, +70, +78 and +80 leaf methods read +2e9c and +327c and write/read byte +365c. 1400be950 (+e8) tests for a non-null record channel. 140e523a0 (+f0) additionally requires channel flags 404h clear and record flag 40h clear. 140e2e440 (+d0) calls +118 with two booleans derived from descriptor and record bit 2. 140e5620f selects 140e37340 when capability 2dh is set, 140e36d00 otherwise. 1413f3ab0 belongs to the one-byte setting EnableKMBufferResetEngineOnNonSLI (1461e397e, 1461e398c, 1461e3bed), initialized to zero by 1461e5af5. Verify adapter +c2c bit 7 separately. The port has no corresponding provider chain.

**[D/E] Y13 · correction to the unissued preflight control.** The preceding statement about both callbacks rejecting an unissued record applies only after the worker-specific early exits. The first fixture equated manager +22fc with the last accepted fence. In fact 140e3af21 writes it after the issue sample and lock acquisition. Repeated with T=D+1, H=48, unissued packet 49, +22fc=48 and a pending preemption. With capability bit 2dh clear, 140e36d00 rejects C00000BB, leaves output and acknowledgement unchanged. With 2dh set, 140e37340 skips preflight, returns 48, leaves D unchanged, sets cleanup cursor T and acknowledges the request. Both reject if +22fc differs from H and the scan sees an unissued, unflagged record. Neither reports successful execution of fence 49. The earlier 8,512 cases used synthetic service results. The new 12,432-case matrix executes the seven actual vtable methods plus +118, before adding independent +22fc permutations.

**[D/E] Y13 · corrected cancellation target.** The first vtable replay used slot +110 (constant 4) as a stand-in downstream of +d0. Constructor 1419a81fb and the table place 140e2cce0 at +118 instead. Replaced that target and retained the initial DEAdDEADh endpoints from 140e3a3fc..403. With independent +22fc values the corrected matrix executes 4,200 ordinary and 8,616 alternate cases, including 2,588 and 7,084 successful callbacks respectively. Valid endpoint handling is separate. 140e2cce0 skips stale and sentinel ranges, rewrites an optional wrapping half-open interval and optional endpoint via 140e30a00 then fences. The port has no equivalent per-record range or proven channel +180 replacement address.

**[D] Y15 · adapter phases.** 140e41a30 publishes phase 2, transitions through the deferred manager and per-provider intervention, and can exit with C000000D before phase 3 if fallback fails. 14196e950 clears six record references and advances internal cursors separately from DMA observation. 141887a3c rechecks adapter availability and can discard a negative internal result on the disabled path. This differs from simply clearing software notifications and marking channels done. See 1418c15d0, 1418c16b0, 1418c1640 and 1418c1560 for separate reset modes.

**[E/V] Y13 · two workers, independent state transitions.** The host Rust worker matched all 4,200 sequence cases and 8,616 fence cases in the corrected 621.01 replay. Compared 30 values each, including return and status, output sentinel, internal cursors, selected record, acknowledgement, cancellation modes and predicate call counts. This measures isolated synchronization callbacks with modeled caller storage and sentinel cancellation indices. It does not verify valid ring rewrites, group recovery, DDI integration, callback order or hardware progress.

**[D] Y13–15 · reset selection and intervention.** 1418b35c0 sets capability 2dh at 1418b3644 after OS build, interface version, EnableMidBufferPreemption and device checks. 1419674dc sets adapter +c2c bit 7 on two routes. Even a single physical GPU requires looking at the secondary route and helper outputs. The port lacks these independent gates. 1418c15d0 calls 1400e6e10, which marks provider state. 1418c16b0 reaches 1400e7190 and 1418c1640 reaches 1400e6e40, which performs separate enumeration and intervention passes. Fallback 1418c1560 reaches 141962310 and preserves the Boolean from 1400e6cd0. 140e422a6 fails this last path with C000000D. The three numbered path results do not determine this status. Completion via 141938380 and two additional calls via slot +160 are separate. Neither the software drain nor 2080220Fh alone proves DMA has ceased.

**[D] S15 / Y13 · two different consumers.** Constructor 1418a3a10 installs 140e98a20 following 1418c19e0. Its +108 method at 141969569 issues 20801823h with one BUS_GET_INFO_V2 entry, index zero, and takes the returned DWORD at +8 for both +19f0 and +45a0. The +380 method at 1418b35c0 accepts bus 3 or 4 directly following the OS/setting gates. The port's existing indexed answer is 3. 141951702 requires bit 2dh **and** a non-null +280(1) descriptor with bit 14 of its DWORD +4 set to advertise graphics/compute 400/200. Otherwise it publishes 100/100. Getter 140dfb260 uses the type-1 mapping at topology +2e1c, count +10 and stride 170h. The reset selector itself only reads bit 2dh. The port hardcodes 100/100 and omitted the separate reset selector. Read-only guest inventory on 10.0.26300.10253 found zero matches for EnableMidBufferPreemption, EnableAsyncMidBufferPreemption, EnableSCGMidBufferPreemption and EnableKMBufferResetEngineOnNonSLI under both driver services. No live driver state inferred solely from registry absence.

**[D] Y15 · fallback distinctions.** 1400e6cd0 handles statuses 11h and 0fh from 14012d2c0 as immediate false and true respectively. Otherwise successful acquisition via 140106ef0 invokes 140156f10, combines its status and releases. Failure marks the indirect +50 field atomically and can still return true when the initial status was zero. 1400eee40 / 1400eef00 request separate ACPI power operations in mode 3. No such fallback or mode handling exists in the port. Pending flag consumption, quiescence and restart proof remain open.

**[D/E] S15 · configuration and adverse controls.** At 1418b35c0 the gate for 2dh is OS major ≥10 and build ≥11050, version ≥2100h, nonzero EnableMidBufferPreemption and (bus 3/4 or adapter +3b6c bit 3 with capability 53h). On that branch 30h additionally requires the Async setting and either bit 3 clear or capability 54h. SCG requires its own setting and clear +c2c bit 7 for 31h. EnableCEPreemption gates 32h. Bit 34h observes the resulting 2dh plus version ≥2300h, build ≥3f7ch, major ≥10 and zero DisableCudaContextPreemption. Unset branches preserve existing bits. A0800301h result +34h can set or clear 53h and conditionally 54h at 1418a8fa9. Clearing 53h need not clear a prior 54h. No such configuration or virtual provider in 7a74432.

Executed stock initialization and granularity selection with synthetic topology, mapped type, version, registry bytes and prior bits. Of 9,120 cases, 3,621 ended with 2dh and only 1,254 advertised 400/200. A baseline modeling the missing bitmap as zero and fixed port answers as 100/100 differed on 5,263 including retained prior bits. Current guest defaults with bus type 3 select 2dh conditionally on this vtable and successful initialization. No mid-buffer preemption claim or additional hardware capability is justified by this test.

**[E/V] S15 · isolated configuration.** The Rust predicates matched 9,120/9,120 cases including the actual stock +280 role lookup, prior bits and both output DWORDs. The OS predicates and registry defaults are separate from the injected setting bytes in this replay. Added independent tests of stale virtual flags, retained settings, both early exits, sequence wrap, preflight transaction boundaries, selection, cancellation and invalid record spans. The 14 host scheduler tests pass. Finer preemption remains unadvertised.

**[D] Y13–15 · rejected work and provider lifetime.** 140e411d9 advances the consumed sequence before 140e405c0. The latter adjusts channel and manager accounting before the 18h test. Only success publishes fence at 140e4086e and sequence at 140e40887. 140e54080 moves a 10000h flag to a predecessor without publishing a fence. 140e576b0 snapshots the channel builder's +5c into record +58 and +5c. Some negative results at 140e58925 and 140e5896e survive later builder operations and endpoint publication. The port does not track these stages. A negative status alone cannot establish a safe DMA rollback.

Fallback 140156f10 brackets record traversal with a provider +168 flag. First-record recovery at 140153e50, later 1403ab430/1403ba220 and GPU +2228 slot +140 have different error handling. Empty enumeration can return zero. The adapter +330 method 140e42600 propagates phase only to secondary adapters. 140dfafb0 uses adapter +c2c mask 8 and clears it. Neither establishes device idleness.

**[A/D] S15 / Y13 · native caller and topology.** 1418a64e5 calls 1418a3a10. Its 140e98a20 table has +e8 → 14193a2e0 and +10 → 1418b26b0. The former initializes +d564 and calls 1418a8980 at 14193abb6 under +c2d bit 0. In the +108 initializer 14196bd43 dispatches +10 following the bus probe. 1418b273c calls +380 for **clear** +3b6c mask 8. 1418a8ffb handles the separate set-mask route after A0800301. The first of these is important for a physical adapter. 14193b01a invokes 141940920 before the paging selector. The stock version initializer uses interface +18, global and per-adapter overrides and 140dedb40 validation. The port negotiates a fixed version.

**[D] S15 / Y13 · descriptor dependence.** 141940920 considers 149 templates, each 20h bytes, then compacts according to device masks and policy. It creates role and engine maps in a 3068h-byte object, with 32 descriptors, 60 role indices and 84 engine indices. At 141942e71..2f4f capability 32h modifies CE roles 0bh–0dh, missing 2dh clears 4000h, and +3b6c mask 8 clears that flag on role 1. Descriptor +30 bit 4 reflects it. 141945350 can clone CE attributes to a separate paging role 1dh before 141944d00 resolves +3058/+305c. Five fixed nodes and paging index 2 lack a corresponding derivation. Real engine masks and complete surviving roles remain to be proved.

**[D] S06 / Y13 · missing context classification and size contract.** 141904562 initializes context +8c to 0bh. 1419080a0 accepts a single signed value below 0bh. At 1419034fe and 141909b6a SystemContext sets zero, a later attempted assignment of 9 in the ordinary branch cannot overwrite it. A missing private pointer otherwise yields 1, and validated private data supplies DWORD +10h. 141903440 and 141909940 have distinct DF5h and C84h sizes. The port uses a DB4h threshold with a common layout and stores no such classification. Its context flags and channel flags need separate sources.

At 14190a225..25e the VA path publishes 3000h, adapter +d03c and private size 1190h for modern builds (1198h on older ones), zeroes both list counts and sets the low two capability bits. The port currently sets private size zero for every SystemContext, 4000h for other contexts, fixed segment choices and only the low capability bit. WDLOG recorded a zero-sized private block for paging fence 49 on 2472. That makes this difference important. Which context factory was used and whether it caused the timeout are unresolved. Verify the finalizer, normal vs VA dispatch and postprocessing before changing either ABI.

**[D] Y13 · command issue milestones.** At 140e3a1ed the sequence is visible before deferred enqueue. 140e3af21 publishes the issued fence after channel checks and the issue counter. A missing channel never reaches the issue, increment or marker. A negative 140e576b0 result still reaches both counters and the atomic issue marker at 140e3b4f2. Immediate failure or queue exhaustion additionally marks 18h and invokes predecessor redirection. 140e36a80 queues addresses with sequence minus one. No direct mapped-progress update proved here. 140e38120 can track up to 18 additional child-channel intervals. Neither the distinction nor the child bounds were reflected in the original reset.

**[D] S06 / S15 / Y13–15 · additional providers.** Device table 140e9dac0 +28 maps to 140e0eb50. Its 10h flag and capability 36h with role flags 02080000h distinguish 141909940 from 140e0f010 → 141903440. Ordinary creation at 140e0f2cd obtains DMA/list sizes from 140e10450. 140e0f31d writes the same build-selected 1190h/1198h for class zero, which then publishes the system context by node. 140e10a10 accepts private classes 2 through 8 and 10, rejecting 0, 1 and 9. A later dispatch may change fields. See 141943f40 for the two descriptor mode flags and 1418b293b..2d95 for related scheduler choices. The prior port conflated the WDK flags, factory and context type.

**[D] S15 / Y13 · cursor publication.** 140e40c52 claims cleanup separately from the processed cursor. 140e402fd publishes the cleaned fence only on the eligible path, with conditional callbacks and pointer clearing. 140e25330 can process intervening rejected records separately. 14196f398..f4a9 restores mapped sequences and mirrors the issued fence into manager bookkeeping only after intervention. Treating that as permission to write all channel semaphores would be incorrect. The +58 manager setter takes its ordinals in reverse order compared with +68 and +78. In particular 140e3af73 dispatches on a different object.

**[D/E/V] S06 · two failing port controls.** On synthetic CreateContext followed by DestroyContext, system flag 1 returned zero and non-system flag 4 returned 16384 private bytes. Both stock ordinary paths at 140e0f31d return 4496 on this build. The VA path at 14190a225 is selected by flag 10h together with the node and adapter predicates, independently of flag 4. It has the same private output. 140e0f561 may later zero the two list sizes. No change to private capacity there. [WDK ContextInfo](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/ns-d3dkmddi-_dxgk_contextinfo) connects the requested size to nonpaged allocation. [SubmitCommandVirtual](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/ns-d3dkmddi-_dxgkarg_submitcommandvirtual) separates capacity and UMD payload. The 2472 trace alone cannot identify either the creating call or the complete private-block lifetime.

**[D] S06 / Y13 · effective submission class.** 140e3bec9..bf5f handles class 0, 1 or 9 and specific zero-submission cases with a separate path. In particular it examines the effective type even if both size fields are zero. A proven paging batch can supply the type in the port without dereferencing a zero-length caller buffer. 140e3c183 constructs a 590h-byte type-1 record for conversion. 140e3c6a0 requires aggregate entry bytes strictly below the residual capacity and relocates entries from 354h to 590h. Returned capacity 1190h allows 383 such entries at most. The existing decoder lacks these checks and exact mutation boundaries. The kernel private type differs from the UMD signature.

**[D/E] S06 · conditional sizing and output preservation.** 140e10450 takes three independent buffer/list requests. Mode 3, or mode 2/4 without channel, selects 3000h/100h/1c8h. Otherwise channel flag 4 selects DMA 3000h, else flag 1 selects c000h, else 20000h. The two list caps depend on +c2d bit 0 and signed +67a8 thresholds 30/60. Each nonzero request at or below its cap survives. 140e0f395 can override all three and 140e0f580 can clear the lists after sizing. 14193b8a0 constructs the segment set, independently. The port's single zero-or-fixed assignment overwrites reserved and companion fields. The 10,000-case host stock replay of the output operations (synthetic channels, role and capability providers and initialized sentinels) returned 4496 private bytes in 7,540 cases and 4504 in 2,460. Every one differs in private capacity from the earlier port rule. No proof of a zero-size context creation on stock.

**[D] Y14 · hardware-engine reset.** 140e569e0 is independent of legacy ResetEngine. At WDDM 2500h and later, absence of required +148 callback at 140e56b7e..6c19 gives C0000001. 14188e440 preserves that status. The port has no such binding and unconditionally begins an adapter watchdog reset and returns success. 141964300 also rejects disabled engines with C00000BB before node checks. A zero adapter-management state cannot replace the separate +476c gate.

**[E/V/D] S06 · output replay and ownership.** The Rust arithmetic now matches 10,000 isolated context results across ordinary, recovery and VA creation using the same supplied service outcomes. The two validators at 140e10a10 and 141908260 differed on 4,083/10,968 from class-only acceptance. Combined validation matched all 10,968. 141903401 increments +67a8 during ordinary construction and 141904453 decrements it in teardown. 14190a2bf also increments the count for the VA route. The thresholds at 140e10582 therefore concern context population. Getter 1400a8040 reads +30d initialized from creation flag 4 at 1419033c8. Getter 1400a7f40 returns physical index +84 (distinct from node +80). Indexing the class-zero publication or nonzero-index override by node would be incorrect. The port currently has no per-physical system-context association.

**[D] S06 · caller data.** 140e0f42f..463 either delegates the private output to 1418d9f30 or clears exactly 51h bytes at D70h. The delegated writer takes identifiers and flags from the real channel, retains D98h..DABh, writes FFFFFFFFh at DB0h and ends at DC0h. The port instead accepted a short DB4h block, wrote two synthetic context handles and four constants, and omitted other fields. 1418b4a62 stores 1419b3030's result at +67e0. Getter +1e8 → 1400a41f0 returns that same object. The successful +d03c mask therefore retains only the +b0 provider's bit for a stable object. The numeric segment still requires provider resolution.

**[E/V] S06 · channel block controls.** All 5,856 old-rule cases differed from the stock channel-output operation. The Rust writer matched every byte in all 5,856 with injected channel, provider, role, sentinels and two outer guard bytes. Actual host miniport calls also reproduced acceptance of short DB4h private creation, synthetic handle/constant writes on a channel-less DF5h input, and the two wrong capacity results. Four callback tests failed before the fix. The channel writer is an isolated test of field composition. Its role- and provider-specific inputs are not yet proven available on live hardware.

**[D/O] S06 · classification and first ownership.** The ordinary class-0/1 constructors initially set +2d0 bit 2, then 140e0e9c4..9d1 clears it and requests creation through +234 bit 3. Selecting a shared channel from the constructor alone misses this override, the descriptor bit-0 branch and the allowed fallback on failed allocation. Fresh primary channels have +48 bits 0/2/10 = 0/1/0 for 0 and 1 or 0/1/1 for admitted private classes at 1418a75ac, before 1418d9e40. 140dffb91 increments +40 upon first association. The port has neither descriptor-based fallback nor those per-channel flags. 141903d7b enforces private bit 3 agreement with node bit 16 and requires bit 1 or 3. Other missing gates include class/role conditions on +18 bits 3/4, adapter counters +6830/+6834 and private +d64 rejection of 2. 141927aa0 latches +14 bit 14 as device state 1/2 and rejects a later incompatible choice after writing inverted bit 1 of ContextInfo.Caps. Destruction of an individual context must preserve that device choice.

**[D/O] S06 · DMA placement.** For the observed two-segment profile Q+5ac gives aperture ID 1, shared object Q resolves at both provider calls, and 14193b8a0 yields +d03c = 1. Its direct loads at 140e0f304/506 and 14190a23b agree with the stock software scheduling capture above. The existing non-GDI flag-4 branch can incorrectly publish zero for both mask and size. With 621.01's ordinary fresh-channel result the observed 3000h DMA cap and zero list counts are explained by +48 bit 2 and descriptor bit 16 combined with creation flag 4. Do not generalize that descriptor bit to other nodes or fallbacks.

**[D/V] S06 / S01 · node gates.** 141942e71..2f63 passes a separate auxiliary DWORD to 141943f40. The returned 80000h or 2000000h mask goes into flags, the auxiliary DWORD into +8. For the exposed GR and CE subset and GR/compute derivatives, flags bit 16 survives normalization and clone copies, bit 0 is clear and bit 6 depends on 2Dh and, for CE, 32h. Video role 2 has a different predicate. 1419403c8..41a tests the first present CE itself for clone eligibility. A later eligible CE does not rescue that branch. 141944d00 can still publish a paging ordinal while skipping the rewrite. Current fixed ordinals cannot express these distinctions. Three additional callback tests reproduced loss of the device latch, failure to honor DMA requests and acceptance of unsupported dispatch/node pairs. Baseline 64 passed, 7 failed with the four earlier controls. No GPU activity.

**[D] S06 · system ownership and per-context bounds.** 140e0f33d and 14190a295 replace the physical slot with the class-zero context. 1419043c0, 141904aa3 and 14190a79f clear by class and physical index even if a later class-zero context replaced it. 141915166 uses the selected primary channel for control 2080110Ch, and 14199a7d6 compares the slot-zero primary in the emission path. Storing handles alone will not close those downstream differences. The concrete constructor at 1418a3a31 invokes the base initializer with +c2d bit 0 set at 1418c1a80. 1418d9eff..f12 replaces only bit 1 of channel +48. The earlier review of 14197ecb0 and 14197f960 also found no direct writes to the two sizing bits.

**[D/V] S06 · affinity, selection, outstanding private gates.** 1418c1b63..6d sets both counts to one. 140e0ec3e..caf only diagnoses mask shape then compares the first selected index with +ef8. On a single member masks 0 and 2 fail, 1 and 3 pass if diagnostics return. 141903954..39f9 maps private +18 bits 3 and 4 to roles 16h and 24h, outside the exposed role set. Independently of GP mode, +14 bit 15 requires a unique device-scoped +d54 match and identical logical node at 140e0f13a..279. Existing mode-zero binding omits this. 140e10980 has a distinct class-2 name check gated by descriptor bit 8 and physical index zero. Do not merge these lookups or the +18 bits 8–11 override with mode-specific +14 index bits in 141983010. The new host callback build passed 73/73 including the original 7 failures, build boundary and class-zero ownership across two nodes. Workspace tests and strict Clippy passed. Additional lookup and flag cases under review.

**[E/V] S06 · node gates and peer lookup.** The original 141942e76..2f41 normalization, 140e0e960 and 141927aa0 were exercised together with synthetic descriptor/device providers. The projection of flags 0/6/16, status, retained device choice and Caps matched the Rust core for 55,296 combinations of six seed roles, three adapter bits, three policy bits, call class, existing choice, old Caps and flag 4. This isolates the consumers after role selection. Two further callbacks failed before applying the private role and peer checks. The revised release miniport passed 75/75 including missing, foreign-device, wrong-node, duplicate, teardown and unique peer cases. A staging tree without the unrelated identity experiment also passed 193 workspace tests and strict Clippy. A successful callback does not prove live channel setup or WDLOG submission size.

**[D] Y15 · recovery hardware boundary.** 14012d2c0 can still return true following failed acquisition at 140106ef0 and setting the deferred state at [GPU+b28]+50 when the initial status was zero. 140156f10 preserves first-record status and ignores the final +140 result. At 14053de80..df18 status 65 allows a final service attempt and is overridden on completion. The port has no corresponding deferred state, polling or first-error behavior. These results are not a DMA drain proof. Determine the reason-2e branch from the selector table before interpreting any downstream control.

**[D] S06 · mode transition.** 141983010 consumes +14 bits 8–11 for the channel slot. +18 bits 8–11 independently feed the child value. Mode 1 clears +14 bits 22–25. Modes 2–4 set this field to one when zero after a required peer lookup. The port leaves these bits untouched. 141982ee0 skips primary allocation on 2–4 but 1419836f6..740 publishes a primary before sizing. 141984400's separate alias path requires +2d8 state 2 and marks a mate, regardless of the independent B15 check. Name visibility for the current object and same-name peers requires tracing list insertion and +70 before enabling the class-2 gate.

**[D] Y15 · reason 2e.** Decoding the table as data resolved 140155ab9's selector at RVA 15608a to 7. Entry 7 of the table at 15603c leads to 140155b27. Its first check requires the resolved object. With no object the status becomes FFFFh. Other branches still require analysis.

**[V] S06 / Y13 · staged integration.** Windows release miniport 75/75 and validate_all.ps1 6/6 with 856-byte maximum stack and no SIMD. CreateContext uses the verified ordinary gate and fresh-primary sizing for the current compact software topology. In the absence of bound hardware identifiers it selects the unpublished channel output. This removes manufactured UMD handles but leaves the actual provider route open. Verified the reset workers in isolation only. They have not replaced the synthetic completion in the DDI. No new device test after 2472. These results establish neither watchdog resolution nor performance.

**[D] S06 · registration is earlier than binding.** 14190333d..35a and 14190452f..533 initialize +70 to zero for ordinary contexts. 1419033ec calls 140e1b5a0 to link the object and increment the device count before private validation. 140e1cca0 has no self exclusion. The port conflates this visibility with gp_valid and explicitly excludes self in a separate redirect path. 141923ef0 routes FFFFFFFFh and 7CDAxxxx names through 140e1cdd0. Trace that provider, visibility changes and caller-specific rejection before changing lookups. 1419838bf..8de and 141983b9b..bbf confirm 404h for the three relevant channel flag bits on newly created children. No inferred IDs.

**[D] Y15 · recovery accounting.** Selector 7 runs one or eight iterations. 140155c27 invokes 1403af9b0 with flags 82h, marks membership at 140155c40, walks filtered records via 140158df0 and repeats 1403af9b0 with 20h. These statuses are discarded. A membership bit is insufficient to establish that the hardware stopped.

**[D/V] Y12–15 · callbacks and reset reproductions.** 1419a81e0 binds manager slots +30 → 1419a9830 and +38 → 1419a9b50. The first groups *ordinals* according to roles, using the selector at RVA 19a9b14 and jump table at 19a9b04. GR 1 and derivatives 17h/18h select 1001c00003h. CE 0bh/0ch select the individual node. Current self-only grouping misses both GR peers. The second preserves status bits 1–31 and uses 14196e830 on this profile. It compares elapsed ticks from the later of the first pending issue and +4bc0 with a 2000 ms boundary, with conditional 60000 or FFFFFFFFh overrides. The port overwrites all bits with 1. Seven new Windows callback fixtures failed on 9e7a724 in the host runner. Synthetic adapter reset changed (semaphore,notified,reported) from (48,48,48) to (51,51,48) and engine reset to (51,51,51). A failed sync was ignored, idle preemption remained pending, missing hardware reset succeeded, paging enqueue lacked a timestamp and the unissued 49 was reported as complete.

**[D] Y15 · DMA wait.** 1403b18b0 selects an intervention using 1402b1d90, then polls every mapped member through +398 and a second busy output at +5e0. Both use the shared F4240h timeout context. 56h at the second interface permits success, 65h admits another check before timeout diagnostics. GPU state bytes +a52/+a53/+a54/+a65 permit early termination. 1403ab1d0 writes timestamped notifications for selected types. External delivery of an event alone cannot establish DMA cessation.

**[D/E/V] Y12 · timing and group controls.** The old self-only and always-responsive rules differed in 3,572/4,435 and 2,510/6,352 synthetic cases respectively. Both new callback tests failed on 9e7a724. 14196e830 checks the sign and zero of the wrapped sequence subtraction, requires all four references, takes the signed maximum of issue and previous completion, computes signed milliseconds and then compares the low DWORD unsigned. Import 140e5d018 resolves to HAL KeQueryPerformanceCounter. 141963bf1 initializes +4bc0 to zero. 140e40959..98e updates it at scaled index 978h when the Emulator global is zero. Earlier 9,120-case preemption comparison masked off two additional writes at 1418b3712..3742 through RtlSetBit (IAT 140e5d120). Bit 38h affects class-5 admission and the extended timeout. Bit 52h tests adapter +45a8 against 1b0h. Neither is in the port's capability snapshot.

**[D] Y15 · interface distinction.** 1402b1d90 requires four clear exception bytes, +5479 set, +5478 clear and membership through 1400eba50. The command route constructs an 80h-byte 1404h descriptor selecting 0Eh or 0Fh and queues via 14053d0d0. 14082ffd0 instead rejects membership, resolves the object via 1406b3f90 and checks +78 before 14082fb50. +548 is data on one object and a callback on another. Establish which object is live before using either result.

**[E/V/D] Y12 / S06 · expanded controls.** Full post-initializer bitmap and granularity differed in all 9,120 synthetic cases before including 38h and 52h. The revised computation matches all 9,120, testing architecture inputs 0, 1afh, 1b0h and 1b1h. 14193a8cc fetches +120 → 141936e00 when +45a8 is zero, prior to 14193abb6. Control 20801701 supplies the architecture component. +288 → 140dfb300 returns descriptor role. None of the port's five roles selects the forced response override. The revised independent mask and progress functions matched 4,435 and 6,352 cases. These are instruction-level replays with supplied role lists and timestamps.

**[D] Y13 · release order.** 140e56001 writes a F00Dh processing marker. 140e38cb0 waits on adapter +122b0 before the node lock and synchronized callback. 140e5690f restores FEEDh even on failure before releasing that guard. 140e39310 skips entries under +f0c and advances the queue. Equal issued and completed fences do not establish an empty queue. Follow 141932e6b and pre-reset dispatch ownership. This marker is distinct from the channel completion semaphores the old port writes.

**[D/V] Y13 · queue ownership across resets.** 141932e63–141932e74 acquires the +122b0 dispatcher mutex across the entire 140e39310 drain. 140e55ed0 shares this guard before node synchronization. 140e37340's equal H/W branch copies accepted to cleaned and acknowledges preemption without moving processed, cancelling the records or advancing the queue. 14009fab0 via +190 in 14196e950 copies the producer to consumer explicitly on adapter reset. The port lacked the common mutex and distinction between these two paths. Operation 2 calls 14011a1e0 with true and c8h and operation 3 with false and zero through 1400e7ba0. Their hardware effects remain under review. The updated submit and query fixtures now pass on the host. Six callback regressions remain red at reset (78/84 pass). No new GPU execution.

**[D/V] Y13 / Y15 · reset ownership and timeouts.** 14011a1e0 changes +2168 and +216c to 1 and 200000, then 0 and the +2170 default. Both supported 1400e7ba0 operations return true on normal exits including failed lookup. This cannot establish DMA quiescence. The marker uses 140dfb760 and 140dfb680 under +7f10 with SFENCE. 140e25080 delegates +70 to 140e22de0. The +34 failure predicate at 140e37630 reads private kind zero on the first applicable record. 14053d0d0's 512-entry command path uses message +78 for correlation and slot +148 for submission. There is still no demonstrated connection between this path and 906f0102h. Added three pre-fix callback failures (78/87), isolating queued equal-fence reset, adapter discard and unresolved DMA. The guest kernel symbols confirm 38h bytes for the x64 dispatcher mutex.

**[D] Y13 · distinct progress and transport providers.** With P from A+ed0 → +18, 140dfb760 uses +4f0 and 140dfb680/630 use descriptors +520/+52c. 14196e950 advances processed and cleaned and ACKs requests, leaving +26dc, +2abc, +22fc unchanged. Review 14196ec80 separately. The QWORD preceding the 906f0102h size/ID pair and its flags at 140eb6a30..3f point to 1402b9f60, consistent with the selector and size. The following 140459bb0 instead produces a one-byte Boolean. 1402b9f60 branches on GPU +f80/+f81 to 1402b1a30, an embedded interface +4688, 1402f7320 or channel +1c0. At 1402f8def this specific method chooses provider +690. +3d8 belongs to 90960101h. The concrete native channel route still needs proof. No local port of this recovery control was found.

**[D] Y11–Y15 · reconciliation and query.** 14196ec80 selects phase 4 with 140e424f0 and has several reconstruction prerequisites. 14196f406 and 14196f43c then read +22fc separately into +26dc and +2abc for each visited pair. Mapped indices 140dfb7d0/6d0/630/680 receive submitted sequence, preemption request, submitted sequence and FEEDh. 140e39500 preserves 141964580 status, tests the modular distance of mapped sequence from cleaned, corrects distances 1..31 via 140e40b20 and 140e25ed0, uses a separate anomalous branch and returns +26dc. The port reads a notification cursor directly and does no reconciliation on restart. Establish restart linkage, movement of +22fc and the mapped buffer before applying those writes.

**[D] Y13 / W02 · RM control routes.** 14011f7d6 validates row length +14 and 14011f90c loads callback +0, confirming the 20h-byte row at 140eb6a30 for 906f0102h. 1402b9f60 checks +8 against 4, substitutes a channel byte at +c. For !F80 && F81, 140648ba8 installs 1402fd810. The generic 4Ch RPC has N+28h body and all N bytes at +48h, subject to local response paths and copyback policy. Separately +690 → 1402f60a0 emits 58h, body 14h, handles and only the first three parameter DWORDs. Verify active flags, request metadata, method ID, both reply paths and channel release before claiming device intervention. Hard-coding one wire layout for all providers would be incorrect.

**[V/E] Y12–Y15 / S06 · offline implementation.** Nine reset and three query/record failures reproduced before their corresponding changes. The host and Windows release targets pass 89/89 including independent sibling-release and pinned-abort checks. Windows six gates passed, largest stack frame 952 bytes. Instruction comparisons against 621.01 again matched 9,120 capability cases, 55,296 descriptor/owner cases, 4,435 dependency lists, 6,352 detector samples and 4,200 + 8,616 synchronized worker inputs. These compare isolated algorithms, with supplied manager state and peripheral calls. No live TDR test.

Records now own admission and issue times, channel identity and timeout policy. Dispatch and reset share a passive KMUTEX. The legacy callback synchronizes record processing with the interrupt, preserves rejected output and distinguishes post-callback failure. The reset DDIs no longer write completion semaphores or advance notified fences. Idle cleanup drops deferred work and acknowledges requests. **Physical intervention remains incomplete.** With outstanding DMA, cancellation or a missing required provider the driver fails recovery. In particular Windows can bugcheck on failed adapter reset. Keep this revision offline. Next cover mapped control, reconciliation, group recovery, actual device response and the original 2472 stall.

**[A/D] W02 / Y13 · shared reply handling.** The live 4Ch miniport path hand-builds a second 28h-byte header, zeroes +14..27 and copies the parameter prefix back unconditionally on both inline and continued replies. The core codec also omits those flags and metadata. 1402fd810 conditionally suppresses parameter copy on an RM error. Check the exact request and response flag words, original length, response length, local interception and upper caller behavior in both branches. This affects controls outside recovery.

**[D] W02 / W07 · parameter ownership and chunking.** 1402fdc3b..dcc7 tests transport result first. Then RM status zero or response bit 0 permits ordinary copy of request N bytes. Transformed parameters use separate storage and returned length. 1402e3ed0 uses provider capacity C including 20h RPC bytes, then 47h segments each carrying at most C−20h. The live port uses 60 KiB, returned parameter length, min-length copy, no continuation sequence matching and raw response status. 1402e3780 and 1402e3ed0 distinguish transport statuses ≥ff000000h, inline ff100009h, send 3 and segmented header-only 51h. Method lookup through 1402c0d20 → 1400f4700 / 1401125b0 exposes 2,936 rows over 84 classes, 2,097 matching their high WORD class, 13 with 800h. Local cache and transformed pointer handling remain separate investigations.

**[D] Y15 · confirmed restart entry.** Registration 108h reaches 141887b90 → 1418a3890 → 14196ec80. Null and inactive adapters return zero, and becoming inactive suppresses a negative exit. 141964580 separately checks mapped progress against processed, then 140e39500 checks cleaned. +22fc is published at 140e3af21 before the builder succeeds. It can differ from the observed fence in either direction. An entry merely waiting in the FIFO has not necessarily reached this publication. Reconciliation copies the published value without a maximum or a DMA-completed notification. Mode 4 calls the manager +b8 provider, false gives c000009ah. Continue with 1419aa160 and mapped ownership.

**[V/E/D] W02 · failure reproduction and continuation header.** All five new miniport queue tests failed before changes. Isolated 621.01 lookup and flag instructions after the 1400f47a0 class sort identify exactly 13 bit-0 methods. Comparing to zero flags gives 3,290 differences in 6,554 cases (3,277 explicitly transformed inputs). Raw return and ordinary copy policy differed at 7/24 and 318/2,160 synthetic inputs. These are policy comparisons, with copies bounded by supplied backing. 1402e4001..409a clears the 20h continuation header and restores length, version, signature and 47h. 1401b3550 then assigns sequence. The port calls the primary constructor again, populating both success fields with FFFFFFFFh and carrying GFID. 1401b53a5 derives C from descriptor maximum less framing overhead.

**[D/V] W02 · provider limit and failed sends.** 1406482a0 → 1401b53a5 selects C=ffe8h plain or ffd8h encrypted, corresponding to 65,480 or 65,464 body bytes. A 131,072-byte plaintext body splits 65,480 / 65,480 / 112. 1401b3550 with non-null sequence output publishes and increments +97c before enqueue. Failure consumes this ID, apart from the command-ring cursor. Both Rust transports advanced only after success, and the old queue test required that behavior. 1402e4020 clears both result DWORDs and GFID on every continuation. All three additional pre-change tests fail, including the failure at wrap. 1401b9510 also has an explicit nested-wait check absent here.

**[D] W02 · control cache and first record.** 1402c4340 sets policy 1, reads RmEnableCacheableControls at 140d64ad0 through 1400f0740, then creates a response table and identity map. 0 disables eligibility. 2 bypasses reads while permitting comparison and population. The lookup can share data across distinct handles via an identity key. Current transport has no equivalent cache. Separately the core frame packer and two tests allowed logical total in the primary RPC length. 1402e3f9a overwrites it with the physical fragment length.

**[D] W02 · cache ownership.** 1402c4510 inserts (client,object) → (GPU +dec, 1402772e0 Boolean) under writer synchronization. Flat responses use the low identity DWORD, except class zero uses 20h. The inner key is the entire command. 1402c40d0 removes a handle pair or a client's identities. It does not purge shared responses. 1402c3e20 removes individual entries, 1402c3b80 entire buckets and 1402c3ec0 preserves 800000h entries during partial purge. 1402c3820 preserves existing bytes on reinsert. Policy 2 compares while retaining the original. The service-key literal at 140d5d880 names nvlddmkm. Exact provider and registration scope are still being checked.

**[D/V] W02 · registered handles and reply correlation.** 14011e370 registers +461c with +4624 then +4620 on the +f81 path, using the GSP owner's existing triplet. Additional object types register via 1402c4c2b. Failed insertions leave the earlier identity or no entry. 20801701h selects flat lookup with flags 1050bh, while 2080220fh and 906f0102h fail eligibility. On builds ≥25850 the cache setting uses 1400f4f70 with selectors 1 then 0 on failure. Query the underlying access provider. 1401b26de requires function and sequence independently for every RPC, and 1401b26f0 sends mismatches to 1401b1480 while the wait continues. Two further live-code tests reproduced corruption by a wrong continuation across wrap and ignoring the terminal status. Two core failures reproduced length and sequence differences. Host now passes 99 callback fixtures and the revised isolated flag/status/copy checks match 6,554/24/2,160 samples.

**[E/V] W02 · independent framing check.** Isolated 1402e3ed0 and 1401b3550 with substituted memory intrinsics and device sender. 294 synthetic lengths, capacities, wrap, GFID, functions 4Ch and 67h, plus failed sends produced 474 attempted records matching Rust in length, CRC32 over inner bytes, assigned and next sequence and overall status. External encryption, payload translation and firmware were not exercised. An additional pre-fix test found raw send error 3 instead of ffffh at the shared mock fragmented wrapper. Low-level publication retains 3, while both wrappers translate it.

**[D] W02 / Y15 · cache invalidation and restart resources.** 1400f4ee0 accepts registry types 4 and 5 and copies the raw DWORD only after a zero query status. 1402c54d0 and 1402c5660 remove mappings before the actual free, including when it fails. Full detach at 140127af4 purges the GPU bucket, 14012a6c2 preserves flagged entries. 20802a02h is invalidated at 14031bce6, 140480a90 and 140480bb0. 14065abaf invalidates 20801803h conditionally. 1402e0120 permits policy reads and changes. 1400a4300 returns A+6600, distinct from memory service +6608. 1419aa160 clears manager arrays, invokes optional scheduling providers, then depends on +88. 1418a90f0 rebuilds +ed0 and calls the existing +6608 provider on restart, with separate failure gates. 1418ae070 reactivates node and engine objects. A watchdog-only reset misses these resources.

**[V] W02 offline milestone.** Host and Windows 99/99 miniport callbacks. Windows validate_all.ps1 6/6, 8 ABI, 175 core and 15 queue tests, 952-byte maximum stack. The live-code flat exchange and mock framing share request flags, physical fragment lengths and sequence reservation rules. A physically truncated reply cannot authorize reading beyond validated data. Full cache, transformed parameter paths, timed event dispatch, physical intervention, and stock-versus-port live capture remain open. No driver loaded for this verification.

**[D] C09b · moved root and channel lifetime.** The [WDK SetRootPageTable contract](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/nc-d3dkmddi-dxgkddi_setrootpagetable) covers resizing and moving a root while the target context is idle. Our HwVaSpace lookup uses the physical address. Moving to a new address can allocate a new AS, bind 00801813 and install the private PDE before ensure_channel_live rejects the existing channel on index mismatch. RootFail then clears that channel's ready flag, which prevents even same-index recovery through ensure_channel_live. Stock 1419a1703 checks the +8380 state before resolving the segment. The only direct writes clearing that byte found in the unwind sweep are 1419a24cd and 1419a2608. Trace their callers and AS lifetime before changing ownership. No evidence yet that the captured 2472 timeouts involved a move.

**[A/D/O] C09b / R06 · adapter role controls binding policy.** 141969031–69 sets A+45b4 from the first four reply bytes of device 00800289 (8 bytes) and ORs A+3b6c mask 8 if the value equals 2. 140429320 selects 2 on GPU+f80, 1 on GPU+5473, then conditional 3/4 and zero. Our CPU route always emits zero for at least four bytes, including on this pass-through VM. Stock telemetry reported Pass-Through, but the RM reply payload needs a direct check. This decision affects the root path, the submission and reset paths that test +f80, and telemetry. Don't assume mode 2 because Windows is virtualized.

**[D] C09b / Y15 · owner and reconstruction.** 1419a21db–237d obtains S from context+78 via vA8, index i via context v38, and P via context v58. 1419a16b0 reuses S+8050h*i, not a table by physical address. The active directory path has existing S+1b0 and handles at +40624/44/64, writes caller and upper directories, sends 20802502 then 90f10106. It has no explicit counterpart of our lazy channel construction. 1419a1bcf publishes before that final control. A later negative result leaves the AS marker and separately affects context eligibility. 1419a84d0 also requires fresh restart allocation at M+9a90 and conditional 1419a8c20 on bit 43. 1418a69a0 reinitializes retained objects, 1418a8270 clears a separate 2000h-byte mapped resource, and 1418c6fc0 publishes P into W+18 before P.v10. The port lacks those restart operations. P here is the scheduler provider under W=*(A+ed0), separate from the context-associated P above.

**[D] C09b / C10a · missing eviction half of the binding.** 1419a2c54–99 tests [NotifyEviction](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/ns-d3dkmddi-_dxgk_updatepagetableflags) in the upper-level worker. If the inclusive work interval covers the last private 512 MiB index it calls 1419a23e0 on the process from +70 and bank from the +128 context. An active direct directory mapping restores its saved entry zero and clears following entries. On the virtual path a zeroed 28h-byte 00801816 request carries S+1b0 at +18h. Failure preserves the binding marker. Success clears it. Both outcomes continue into normal encoding. No channel destruction here. Our four-level CPU writer consumes Repeat alone, preserves a private slot by physical address even for eviction, and does not bind the eviction to the process. Audit the actual level count, update method and indexing before translating this trigger.

**[D/O] C09b / C10a · observed geometry source and mapping contents.** 14196bbd0–e5 replaces +3b50 from device 00801806 reply +4, measured 15h on the stock guest. 1418b298f–9c5 selects bitmap bit 75 for this and architecture 1b0h, hence the 1419a72f0/6640 pair. The attribute table bytes at 140e9fc68 indices 4 and 6 are 2 and 3. Queries 13/14 describe three levels, 16-byte middle entries in the ordinary profile and GPU physical updates. Our port advertises a 47-bit four-level CPU path. In particular, 1419a1a83–1aed still attempts the caller mapping after the private source mapping failed. Cleanup on partial setup unmaps only successes, upper then private then caller. 20802502 on the subdevice carries four DWORDs (client, device, zero, AS). Final 90f10106 on the AS has the reversed range 1..0, a single descriptor with shift 29, and no ordinary local installation when the provider gate is clear. Don't infer completion from success.

**[D] Y15 · scheduler mapping ownership.** 1418c6470 publishes then clears its aligned base allocation. 1418c6520 in the extended provider obtains FF0000FA with 4C44444D, maps the returned handle via 141961e00 and clears 4*N bytes before publication at +4f0. Extended teardown detaches before unmap and releases the separate auxiliary mapping first. No evidence of carrying the previous hardware progress words across this reinitialization. Our per-channel progress mapping has a different lifetime.

**[D] C09b · private virtual address range and owner.** 14191e820 initializes +1a0/+1a8 to base zero, size 1000000000h. Its special branch 14191ec20 selects 20000000h or 100000000h base and 40000000h size. These correspond to indices 0–127, 1–2 or 8–9 in 512 MiB units, all within the first 4 KiB that 1418af0c0 maps. Our HwVaSpace reserves the last 512 MiB of the first TiB and installs a single private PD2 entry. 14191f300 instead consumes the range and creates a 90f1h object at +1b0 before root publication. Verify the concrete process constructor, alternate predicate and allocation parameters. For the two-segment profile 14009f5d0 reads Q+5bc (local segment 2) on each of two independent query-14 lookups. 1418b2ea1 selects 44 bits on the non-linked, build ≥22621, architecture ≥1a0h path. Initial setup uses 40.

**[E/V] C09b / C10a · pre-change replay.** Emulated 1419526f0 and 141951e00 on 1,728 states with valid level indices and varied initial output. Compared with the actual Rust writers on bd5d8ec. All 1,728 caps disagreed, as did 1,536 level descriptors. For build above 3810h, DDIs ≥2100h and 44-bit addressing with local provider 2, defaults give flags DDh, mode 2, three levels (9,8,15) with sizes 1000h/1000h/40000h. 1461e5b3f/50 sets the defaults. This is a conditional replay, not a live read of the flags. Separately executed 1419a16b0 and 1419a23e0 with synthetic segment, RM and memory services for 3,072 bind/reuse/eviction cases. In 194 cases initial binding failed after setting the active marker. The current port has no corresponding process-bank state or withdrawal operation. The test captures all control request bytes, map/unmap order, status, directory mutations, saved state and retry effects.

**[D] S06 / C09b · WDDM process ownership.** The 14187dfa0 → 1418abbc0 path clears output +8 before allocation and returns C0000017 when the adapter is unavailable. At interface ≥2400h argument flags mask 4 requires +20. Bit zero selects system-process reuse via A+1fc88. Both a fresh 40c18h-byte derived object and a reused one run 141924430. 1419211d0 installs 140e9da40 through 14191e820. Its ordinary DDI descriptor provides bits 0–2, so bit 3 selecting the special 1 GiB range is absent. Our create path allocates a new ID and wrapper every time, skips the flags and readiness checks, and frees the wrapper without the cache release path.

**[D] C09b / S06 · prior AS activation.** The derived process v08 (14191fdb0) reaches v40 (14191f300) after two RM hierarchies. For the AS it selects device and client per bank, handle FF000850h + A+178, 90f1h flags 5, size from S+1a8, big-page size 10000h and base from S+1a0. It then records +1b0, calls 00801812, conditionally calls 90f10103 for +1d8, constructs dependent resources, reserves 2000h bytes within the range and conditionally queries 00801809. Our executor creates an externally owned space with flags 8 and a new handle under the internal device at SetRoot. A flag change alone cannot establish this hierarchy or allocate its backing directories.

**[D] S06 / C09b · construction defaults can change before allocation.** 141924430 first obtains P+60, then uses 140e1d570 with prior P+58 unless interface ≥2400h and argument mask 8. Non-system sets P+1d8, obtains a first range at +230/+238. Both request another at +1a0/+1a8 after checking A+3c90. Any nonzero final status fails outer initialization even after output publication. This changes both the binding indices and whether 90f10103 is issued. Only then are process flags, handles and optional parent fields refreshed. Ordinary fresh activation invokes v08, system reuse skips that step. Destroy v00 reaches v10, a different operation. The port omits the range acquisition and parent lifetime.

**[D] S06 / C09b · sizing provider and release.** 1418a7dd0 consumes VA control 90f10107, taking reply QWORD +8 into A+3c90 on success. 140564ee0 writes 20000000h when GPU+f81 or (+5475 and not +547f), zero otherwise. This is extra reservation space. The port has neither a matching provider nor a callback at DXGKRNL_INTERFACE+118. Release via 140e1c180 decrements P+10 atomically, deferring cleanup when IRQL exceeds 1 or the resulting count remains positive. P.v00 first unregisters the active list if needed. Cache clearing is identity-dependent.

**[E/V] C09b / C10a · offline directory replay.** New Rust geometry matched 2,880 isolated stock queries including diagnostic indices, segment variants and reserved-bit sentinels. The per-bank engine matched all 3,072 synthetic sequences (1,109,289 compared values). Eight Rust tests pass. Hardware activation still uses the previous geometry pending the matching device, process, mapping and GPU-update providers.

**[D] S06 / C09b · distinct reservation and cleanup passes.** For non-system, 140e1d570 requests E0000000h bytes starting at 20000000h with AllowUserModeMapping, then 100000000h plus A+3c90 at 100000000h without that flag. System requests only 20000000h plus A+3c90 at 20000000h. The same 30h-byte structure is reused. 140dfa71c takes an additional registration reference even on an existing link. 140dfaf88 releases via v10. P.v48 → 141926d00 frees +1bc, +409dc, +409d8 and conditionally issues 90f10104 before freeing +1b0 even if that control fails. P.v68 can run twice during teardown. Ours has no counterpart to those two ownership passes. Verified import slots 140e5da80, 140e5d608/610 identify KeGetCurrentIrql and MmMapIoSpace/MmUnmapIoSpace respectively.

**[VM/D] C09b · platform policy and system identity.** Read-only guest CPU query observed Microsoft Hv at 40000000h and KVMKVMKVM at 40000100h. 1401c48f0 checks all 16 aligned slots. The highest known signature selects KVM here and 1406607a0 sets the guest flag. 140122b80 additionally requires PCI discovery, physical-role and conflict checks to publish pass-through. CPU evidence alone does not imply the value of GPU+f81. The port currently replies zero without those checks.

**[E] C09b · reservation replay before implementation.** Isolated 140e1d570 with both original bounds helpers and a substitutable callback. 4,000 cases covered positive and negative statuses, caller-mutated flags, repeated handle inputs and wrap boundaries. There were 2,520 one-call, 780 two-call and 700 zero-call cases. Exercised 140564ee0 on 54 provider states with substituted object lookup. Missing lookup returns 22h without touching the response. Neither path exists in the current release.

**[D] S06 / C09b · process and device publication.** 14191cc06 takes constructor descriptor +8 from W+0 on fresh process creation. Two successful SYSTEM registrations on the same cache entry can return identical KMD handles. Initial count zero, construction and registration each take a reference, reuse takes one more. If still linked the first destroy drops two via unregister and v10, then a second destroy drops one. Last attached-device removal can independently invalidate the cache. At 14187d789–795 null device arguments return C0000017 despite an invalid-parameter diagnostic. Gate failure clears Q+0. Construction failure clears Q+0/+18, and success copies back D.vA8 (1400a9a80 reads D+128) to Q+18. Our code returns provider-specific failure statuses and can retain stale input handles. Investigate failure and cache lifetime together before reuse.

**[V/E] C09b / C10a · core milestone.** Windows validated six gates with maximum frame 952 bytes, 8 ABI, 175 core, 15 queue, 11 new MMU and 99 miniport tests. [Process reservations](src/nvidia/src/mmu/process.rs) matched all 4,054 synthetic cases, including 48,642 compared values. [Root operations](src/nvidia/src/mmu/root.rs) and [geometry](src/nvidia/src/mmu/wddm.rs) are isolated until GPU paging and RM ownership can be activated together. The production miniport continues to publish its CPU contract. No new driver load, hardware result or resolution of 2472 asserted.

**[D] C09b / S06 · affinity and failed root installation.** On 621.01, 1419044f0 selects the first in-range set bit of the affinity mask (zero if absent), distinct from NodeOrdinal. 1419a21b0 gets this index from C+84, primary channel H from C+2C8, P from D+128 via D.vA8, and uses a per-index root bank of P. 141889048–65 calls C.v98(0) on negative dispatch. 1400a7fa0 sets C.byte2D0 mask 20h or increments C.d6C, and the caller sets C+234 mask 4. Our install-time channel creation and invalidation of readiness lose this separation. D+F0 also links into P+C0 with count P+D0. Still tracing all primary-channel constructors and later consumers of the fault state.

**[D] C10a · page-table dispatch.** 1419a32d0 routes level zero to 14199dc30, otherwise to 1419a29f0. In the CPU path progress offsets the first index, primary and secondary sources each advance 16 bytes per entry unless repeating. 1419a0a00 writes the secondary low word first and the primary high word second, except a primary zero mapping replaces both. 1419a1440 uses an 8-byte destination at level two. Segment-base adjustments, capability 74 scratch, 14199d760 association bookkeeping, a possible extra pass through 14194a7c0 and root eviction are missing from our four-level CPU implementation. Capability 75 alone does not establish scratch use. Leaf encoder and large-page helper analysis in progress.

**[D] S06 / Y14 · availability writer found through the embedded interface.** A direct displacement scan found 154 comparisons and one clear of +476C. 1418c1d39 initially zeroes A+4458..494F. 141936503 constructs S at A+45C0. 1400f6010 → 14010a5F5/608 passes S through descriptor +58, then 1400f6b69 writes S+1AC=1. The clear at 1400f765d precedes a callback via S+1B0. 140df62bb also clears before 20800167. Our use of Started as the only eligibility condition in recovery, and no equivalent checks in CreateDevice/CreateProcess, omit an independent, revocable RM binding. Follow callback and failure paths before wiring.

**[D/E/V] S06 · exact admission replay before editing.** Replayed 14187d770/14187dfa0 through 141920f00/1418abbc0 on 5,616 synthetic cases. Injected allocation, constructor and initialization outcomes, replaced activity/registry services and diagnostics. Process returned C0000017 in 3,648, C000000D in 600 and success in 288. Device returned C0000017 in 984 and success in 96. Three miniport tests failed on 2a6a5fa. Null device returned C000000D, unavailable device retained hDevice, unavailable process published a new handle. At interface 2400h and above Process flags bit 2 requires a non-null VM worker at +20 before factory work. Our structure ends at +18. 140de6fe0 does not prove serialization of the cache. M.v28/v30 at 140de96c0/140de7e40 use transient locks for activity counts. No spinlock should cover a reservation callback.

**[D] Y14 / W01 · deactivation.** 1400f6d6c retains S in [GPU+B28]+10, and the positive write precedes subsequent fallible initialization. On 1400f75a0, GPU+A58 is set first, followed by optional S.v350(A,2), synchronization selected by IRQL, availability clear, S.v1B0(A) and recovery services. 140e26890 forwards to 140df8560. 1418b3a30 independently writes F10=1, F0D=4 and dispatches 140e424f0(A,7) only if F0C=0. A single lifecycle flag cannot represent this sequence.

**[D] C10a · exact mapping templates.** 14199acc3 and 14199b595 give source validity precedence (both 0 and 2 yield a literal invalid 0, 3 yields 8). Our CPU writer prioritizes bit 1 even on invalid. 1419a66f0 uses a lookup at 140e9fc78 for the low attributes, with read-only and cache inputs. 1419a6640 and 1419a65a0 instead use 140e9fc68. Segment base, allocation, driver protection and peer state determine address, aperture and kind. The constant kind 6 and shortcut cache selection at the port boundary do not cover these branches. Hardware effects of tracking and kind correction remain open.

**[D] S06 / W01 · teardown.** 14187ebd0 returns zero on null device or negative delegate. 14187f1f0 rejects null adapter, null process or process low dword DEADCAFEh. The current port rejects the first case and dereferences the sentinel. A+6738 is a separate SystemDevice handle published on success and cleared on D.vD8() without checking pointer equality (141921584). D+F0 detach under P+18 decrements the count only once. Zero plus matching cache evicts the SYSTEM process. 140e1dff0 clears outstanding D+128 pointers on final P teardown. Our current unconditional wrapper free and stale device process numbers lack these transitions. 1418af250 recognizes only reasons 0 and 1, and BC8=2 plus C2C mask 10h govern the separate readiness clear. The port currently discards its active adapter for every reason.

**[D] C09b · descriptor and reservation inputs.** 1418abc91–abcd4 uses caller bits 0–1 plus the result of 141902510 in bit 2. This predicate compares current process image identity. Its file-ID and path fallback require further analysis. WDDM VM bit 2 does not set this flag. Descriptor bit 3 is unreachable here. The separate caller bit 3 bypasses reservations and v08 from 2400h up. 14175832d in a gap in unwind coverage writes GPU+F81 on encoded role 1 (original role 2). The near-identical offset at 1403254d7 belongs to other objects. Combined with 140564ee0 this establishes the 512 MiB estimate for role 1. Still verifying the actual choice of role on the guest.

**[A/D] W01 · interface version labels.** Guest SDK 10.0.26100.0 d3dukmdt.h defines WDDM 2.7 = C004h, 2.8 = D001h, 2.9 = E003h and 3.0/3.1/3.2 = F003h/10004h/11007h. Our ABI aliases 2.7 to 2.6, mislabels 2.9 through 3.2 one version later, and names the 11007h table 3.3. Active registration B004h is correctly 2.6. Verify version selection separately from the registration size. Guest WDK 10.0.28000.0 dispmprt.h confirms the reserve callback at +118 used by 1400a998e.

**[E/D] W01 / Y14 · admission and timeout details.** Ran 1,152 synthetic cases each for 14187cf60, 14187ebd0 and 14187f1f0 with injected delegate statuses. Allocation rejection clears +18 before inner validation. The only surviving negative results in dispatch are C000000D, C0000017 and C01E0009. 141964300 validates active binding before phase and reason. It rejects phase nonzero plus reason 2 or 3, then consumes latch -1 and rejects old 1. Device creation accepts old 1 when stopped. 141887a3c always rereads availability, 141887c39 rereads after negative restart only. The current reset code cannot express concurrent deactivation or the fallback 14196e950(A,0).

**[D] W02 / W01 · session validity precedes sizing.** Only GPU+F81 reaches 1401b6ded. In 1401b9cb0, zero 00010001 command status is followed by parser 14064a0e0 with callback 1401b35a0. Nonzero callback context overrides parser status. Only zero effective status reaches +E51 publication. The Rust handshake can currently mark Ready even when response bounds or decode fail, or when an event arrives first. Do not count Ready alone as proof of a usable role-1 session. Separately, 1461e2570 and 1461e6ac1 select 11007h with 608h bytes in both stock builders. This is WDDM 3.2 in the matching 26100 headers. Newer 28000 headers name 11008h 3.2 as well.

**[D/V] S06 / C09b · allocation publication.** Four further miniport regressions reproduce on the creation and destruction wrappers. Admission failure retained the resource and could reach a successful allocation, null destruction returned C000000D, and a create with flags bit 0 synthesized a resource handle. A stress case filled the 8,192-entry array, then successfully used independent nonpaged storage. Avoid introducing an artificial allocation ceiling. 1418c89f0 iterates and releases even without a resource publication, finishes with M.v2E8(0). 141882c57 rejects inactive opens by clearing just the first device-specific handle. 1418d37b0 resolves through 1418c3310 and publishes individual 60h-byte opening objects before late checks. On failure 1418cc7d0 unwinds staged openings. The port prevalidates the array and invents an ID. 14196e950(A,0) separately walks outstanding ring entries and performs software retirement without proof of hardware completion.

**[V/E] S06 / C09b · process and device replay.** Host clean staging passed 114 callbacks, workspace tests and Clippy. Replayed 1,296 Process and 432 Device cases against the actual callbacks. Public status, returned handles, device-to-process association, SystemDevice presence and latch matched the comparable 2600h subset. The larger 5,616-case set additionally injects constructor and initialization outcomes and older interface versions. Separate callback tests reproduce and fix null Device teardown, allocation rejection, resource preservation (including a full model table), inactive Open and null allocation teardown. Tests exercise two reservations, a second-call failure, VM worker bypass, recursive release during reservation, cache eviction while handles remain, and teardown after unbinding. The implementation pins outstanding OS handles through failed reuse. The stock final-free path for multiple overlapping references still needs actual lifetime evidence. No live verification.

**[D] S06 / W01 · allocation registry and ID resolution.** 140dfba60 and 140dfbaf0 insert and remove each stable object under short synchronization, maintain a count and release after unlink. Open resolves {32-bit allocation ID,1,0} through A+1980.v208 into a temporary tracking node before private validation. D.v178 removes associations and v170 handles device membership. A pool allocation is independent of our aggregate 8,192-entry table. 1418d5a30 reconstructs many private fields, including +AA..FD relative to P+10. The port writes a single derived size at P+CE based on signature words. Investigating the actual callback pairing and conditional descriptors.

**[D/V] W02 · false startup completion.** Newly reproduced on an extracted, otherwise unchanged startup loop and mock DMA queue. A reply differing only in the high half of its sequence published the wrong client (01000000h), invalid configuration type 6 returned success, and an early INIT_DONE hid a subsequent command status of 42h. 140127050 allocates a zero-extended 32-bit sequence, 1401b2718 compares the entire returned QWORD and command bits 23..0. Bit 24 missing is diagnostic. 14012732e rejects a return larger than the C000h request with 9Eh before testing command status. The current receiver silently clamps the declared size. Transport truncation, subsequent event dispatch and DMA retirement are separate obligations. No link to the 2472 crash has been established.

**[D] S06 · two distinct handle lifetimes.** 1419b1710 selects the Acquire/ReleaseHandleData interface block from version 5010h, offsets 120h/128h. 140decf2d passes the OS ID request and separate release-record storage with no adapter argument. 140dede38 delivers a 10h-byte aggregate by value. This relationship is absent in the port. Separately 14193e400/14193e850 maintain internal 32-bit tokens under a guarded mutex (imports 140e5d548/550/558), with sorted membership and retries on collision. These tokens and the dxgkrnl release records have different ownership and synchronization. Tracing normal and failure retirement.

**[V/D] W02 · response bounds and flags.** Three additional failures on the old queue loop. It skips the correlated missing-bit reply in favor of a later response, returns 42h when the response declares C001h bytes and reports success after clamping an eight-byte declaration to an empty payload. The first two expectations follow 1401b2718 and 14012732e. The last test requires safe rejection of an incomplete buffer, with the stock status still unproven. 1401b8c32 passes S+69f60 and S+69f68 to the RM arguments at +98/+A0. 1401b9e39 releases this temporary reference only after successful configuration.

**[D] W02 · dispatch, deadline and teardown.** R620 1401b14cb reads the raw RPC function. 1401b1557 subtracts 1003h and performs unsigned range checking. Neither 1001h nor 1002h enters that table. The alternate 1401b1500 dispatch begins at 1006h. The Windows port treats 1001h as a completion and runs a CPU sequencer for 1002h in several polling loops. Reviewing both across all operations. 1401b95e5 derives its timeout from the GPU and session flags, not a fixed ten seconds. 1401b9687 tests completion before sampled expiry and 1401b6d90 retries conditionally. 1401b9e39 references the temporary object only on successful decode. Failure paths have distinct cleanup.

**[D] S06 · failure cleanup.** Open rolls back H publications before freeing the tracking array and draining the acquisition context. 1418cc870 closes in forward order, skips null entries, and continues after an association-removal failure, retaining the last v178 status. H+28 bit 15 bypasses that removal. A+260 synchronization protects unlink before device v168/v170 and conditional finalization. Our path lacks the acquired-object list and reference lifecycle.

**[V/D] W02 · wrong event generation.** Mock BAR offset 200h changed from zero to 12345678h both while waiting for initialization and while awaiting an ordinary RPC. The test supplied the older sequencer event followed by a correlated reply. A third regression returned the legacy event's 1Dh instead of the actual command's 42h. This is a protocol selection error across the live loops. The separate unused hardware-core boot fixture in gsp_transport.rs also claims R620 but exercises GSP_SET_SYSTEM_INFO, SET_REGISTRY, legacy init events, GET_GSP_STATIC_INFO and GSP_INIT_POST_OBJGPU. Its tests do not establish R620 boot parity. Review it independently.

**[D] W02 / Y14 · restart scope.** The port requests a PCI function reset after any failed startup, then retries once if reset did not report pending, regardless of final reset status. 1401b6d90 and 1401abbc0 instead distinguish conditional eligibility, limit, session count and cleanup. Starting with unconditional release_dma risks discarding the partial boot's pinned buffers if previous teardown did not observe halt. Separate the reset request and successful completion from proof of device quiescence before permitting another generation. Also review the pending query lifetime in pci.rs.

**[D] S06 · handle release order.** 1418c2050 drains temporary acquisitions in FIFO order. It calls V210 with all 16 bytes of the record before unlink and free, including on later Open failure. A failed V208 returns no release obligation. 1418ca690 calls A.V10 before H storage is freed at 1418caa70. These two releases must be tested independently.

**[D/E] W02 · transport version binding.** 14011fc50 resolves BOOT42 1B2xxxxx through 1402e14f0 row 41h, whose registration at 1401ab8c0 selects vector 140ed52c8. 14174e900 and 14174ecf0 restore initial tables before each pair of version selectors (14174edf0 and 141752980). The port has no such dispatch state. Offline execution of the two selectors across 525 and 562 version inputs found 382 changes across 205 and 66 operation slots. In the second table relative +A0 the binding becomes active at 18070000h and returns to its initial state at 1A070000h. The initial transport version 300B0000h and every 210h tag must establish both layouts. Selector evidence does not prove operation bodies.

**[D] W02 · event ordering.** Guest REA confirmed the two legacy IDs fall through diagnostics in both dispatch modes. 1401b9588 selects restricted dispatch for 10001h / 10005h, conditional on 14011da10. The six allowed event IDs are 1006h,100Ch,101Ah,101Ch,1020h,1024h. Ordinary 1025h and 1029h set fatal +69ED3, while 101Ch updates +69ED1. 1020h emits a structured notification and increments a counter. The live loop's local count does not perform these actions. 1003h and 1004h require actual delivery to registered consumers. Independent of the startup fix.

**[D] S06 · backing lifetime.** Vtable 140e9a5a8 installs atomic add 140dee990 and decrement 140dfc3c0 at V08/V10, count at A+08. 140dfc400 unregisters if linked before releasing the construction reference. Creation and registration own one reference each. Each published H holds an additional reference. 1418c8b2b processes outstanding associations and 1418d47f0 sets H+28 bit 15 without unlinking H or dropping its A reference. A survives destroy until the last Close. The port can free A storage while opens survive. Associated counters A+230, D+40 and secondary A+200 have distinct owners. VF8 is A+D8 bit 51. VF0 checks A+20 mask 8800h.

**[E/V] W02 · binding rerun.** All nine previously red mock-queue cases pass with 126/126 host callbacks overall. Added coverage for prefix effects on rejection, preserving pinned DMA until success, clearing a stale static projection and testing completion before sampled expiry. The 47-tag decoder matched all 10,870 traces including nonzero statuses. Across 3,032 shuffled synthetic versions the two tables matched 821,672 operation selections, comparing the chosen revision and its predecessor against stock binder output. These tests cover version selection and configuration only. Concrete handler semantics, deadline and recovery, remaining asynchronous events, the role predicate outside the physical R620 path and live startup still require evidence.

**[D] W02 / Y14 · conditional retry.** 1401abbc0 initializes retry false. Failures at +7E8, +878/+888 or +770 return without enabling it. Only +778 failure can request retry, subject to GPU state, counter, platform and policy checks. A token and remaining attempts are necessary. The 1401b9510 timer uses 14011a3b0 with a 1,000 multiplier. 1400fb770 uses KeQueryTimeIncrement (IAT 140e5d248) and a 100 multiplier on tick time. Continue tracing the base interval, flags and abandonment of outstanding DMA on timeout.

**[V] S06 / W01 / W02 · Windows gate.** On the guest, all six validation checks passed with 9 ABI, 175 core, 10 GSP configuration, 15 queue, 11 root and 126 miniport tests. The maximum image frame was 952 bytes. Windows linker warning LNK4216 for exported DriverEntry remains. No driver loaded. This checkpoint fixes correlated startup and callback admission, wires pre-construction process reservations to the Windows callback and corrects version labels. The current B004h registration remains unchanged. A test pass does not prove hardware parity.

**[E/D] S06 · outer return contracts.** An offline run of 141882b70, 14187b270 and 14187e4b0 matched 864 combinations each of input validity, admission state, counts and injected statuses. Open uses the same three-error filter as CreateAllocation. While inactive it clears the first valid entry even at count zero. Close and Describe convert negative delegate results to success, including missing inputs. Our Describe returns C000000Dh and fabricates dimensions. WDK 28000 d3dkmddi.h resolves the 10h-byte release record. Acquire writes only the pointer at +0 and the caller supplies Type 1 at +8. Both callbacks require IRQL no higher than APC_LEVEL. The OS token is distinct from both the returned allocation and device-specific publication.

**[E/D] S06 / W04 · partial publication.** Ran 1,320 combinations through stock 141882b70 and 1418d37b0, real acquisition list helpers, release drain, rollback, 14187b270 and 1418cc7d0 using synthetic OS resolution, allocator, association services and established private flags. 20 successes, 1,020 C000000D, 280 C0000017. The first failure closes published entries before returning every acquired OS token in FIFO order. A failed tracking-node allocation gives C000000D. Failed batch or opening storage gives C0000017. Each opening adds one A reference and sets H+28 to 3FFCh OR mode after registration.

**[D] W04 · private representation.** 1418d5a30 selects the target extent field using the caller's original P+10 bit 50 before replacing the descriptor using allocation V168. It also publishes A+20..48, normalized selectors, A+A4 token, packed layout, A+19C record, priority, extension and display-dependent fields. No check of the three port-specific signature alternatives gates this rebuild. The same serializer serves Create and Open, with distinct buffer ownership. Resolve the source of each field and preserve unrelated input bytes. D.VE0 reads D+C0.

**[V] S06 · port reproduction and WDK bounds.** Four old callback regressions reproduced. An OS ID with no resolver became a manufactured opening. Failure of the temporary array did not precede private validation. Null Describe returned C000000D. Inactive Open with count zero and real spare first-entry storage preserved a sentinel cleared by stock. For the last case the WDK contract only authorizes exactly NumAllocations elements (DXGKARG_OPENALLOCATION, d3dkmddi.h). A nonnull pointer with zero elements provides no proof of writable storage. Retain this documented bounds exception, preserve the first output at zero count and test stock's first-output mutation whenever count is nonzero. The worker also returns success for a *valid pointer* at zero count if its zero-sized allocation succeeds.

**[D] W04 · Describe and serialization.** 1418a3454 forwards the allocation itself to 1418cd590. The port invents 1×1 and format 21 on zero fields. Stock uses original dimensions with an alternate height from A+198, signed 12-bit selector and caller format through 140dfbd10, packed multisampling and both refresh words. Type 5 with selector 2Ah decrements the returned denominator. Null allocation produces no output. 1418ca268 copies P+BA..10D, 1418d0a12 snapshots pitch at A+1AC and 1418d0a1f stores the size and inclusive upper bound. 14191d5cc proves D+C0 is device creation flag bit 1. M.V1C8 returns M+5268, making bit 62 adjustment and output mask P+1E2 display-dependent.

**[D/E] S06 / W04 · outstanding device bindings.** D.V180 at 141927ca0 owns an explicit sweep. 141928942 handles internal bit14 opens with ID FFFFFFFFh first. 141928a47 repeatedly removes ordinary device list heads through 1418d5920, 1418ca690 and 1418caa70 without V178. H retains A, D owns H, and ordinary device destruction has no separate wait for an H-held device reference. The old port simply frees D. Separate D+198 records are another destruction pass. In the separate Describe converter 140dfbd10 synthetic runs found 92/142 zero selectors and selector zero preserves a nonzero caller format, otherwise returns 28.

**[E] W04 · configuration replay.** The previous private writer differed in 2,048/2,048 synthetic cases affecting 240 distinct byte offsets. The reference executes the actual stock allocation constructor and serializer with non-display, saved-layout-absent, no extension and externally supplied sizing, page choice, capability and token. Half the cases serialize over the original input and half over a different destination. Evidence covers writer effects only. 140dfbd10 also special-cases selector 25h when the alternate format equals 28h, in addition to selector zero. Outputs are D3D formats and FOURCCs.

**[D] W04 · page policy and identity.** 1418d20e0 uses different selectors for the placement response R+54→A+7C..7E and the size/feature-driven A+70 used by 1418d5a30. 1418d0878 preserves pre-multiplication height at A+198 for the non-peer case. 1418cc030 can multiply storage and height later. 1418cfec3 requests a unique A+A4 token when normalized A+E0 intersects 02240000h (V100 on 140e9a5a8 included). Missing provider or zero token fails on that path. 14193e400/850 share the sorted, locked token set with processes and use the previously identified system RNG provider. The port lacks both policy decisions. Trace token retirement and G+C40 configuration before integrating these providers.

**[E/V] W04 · isolated writer and Describe.** After correction, zero changed-byte discrepancies across the same 2,048 private buffer pairs with externally supplied provider values. 19,446 synthetic converter and Describe comparisons also match including signed selectors, format overrides, refresh underflow and untouched tail. This establishes isolated transform behavior. Device integration, placement, special layouts and live use remain open.

**[D] W04 · page selectors.** 1418ca132 takes low bytes at P+72/76/7A masked EBh (including bit zero). 1418d03d3 clears bit 20 of A+D8. The port previously preserved this bit. 1418cdb70 combines version checks and globals 1413f432b/d for C+5/+D, C+1C from M+3B48. 1418d264e normally selects 1000h, can select 1 given local eligibility, then 3 for large or forced allocations. Automatic and forced-only 3 use different size and alignment rounding. Bit 30 supersedes these results. The port always rounds the size to 4 KiB. Resolve configuration and R+38/4C before applying larger granularity.

**[D] S06 / W04 · token retirement.** Terminal 140dfe9c0 reaches 140dff262 only after draining residual associations and disposing A+50. A nonzero A+A4 with a live service at [A+18]+EE0 invokes service V20 at 140dff28b. A registered allocation with N ordinary opens drops from 2+N to N upon retirement. The internal token can therefore outlive the VidMm allocation handle until the last opening is destroyed. Do not release an internal token with an OS lookup cookie.

**[D] W04 · configuration.** 1461e56bf uses RtlGetVersion (140e5d4a0). For WDDM ≥2100h the three inputs 1413f432b/c/d resolve via names at 1461e8110/8150/8190 to WDDMv21Enable2MPageSupport (build >3810h), WDDMv21Force2MSizeAlignment (default 0) and WDDMV21EnableDualPteForCPUVisible (default 1). 1461e46a1 queries overrides. The port omits these controls. A+75 bit 6 can change A+D8 bit 11 and A+E8 bits 21 and 26 through 1418d1a39. V50 and Q.V1B0 affect selector normalization beyond the ordinary mask fold. Process init 14192444e refreshes the internal P+60 token even on a reused system object. This is separate from its existing reserved VA and public handle reuse.

**[D] S06 / W04 · driver-private identity and placement.** M+EE0 is per adapter (1418c3503/140df9afd). On final process cleanup 140e1e02d and 140e1b49c each retire and clear nonzero P+60. The clear prevents double release. 14192444e overwrites the field without reading a previous token, so the lifetime of older tokens on cache reuse still needs tracing. The manager retries duplicate candidates using the same node. A zero candidate can enter its list even though the caller rejects zero. D.V20 resolves to 1418cc7d0. Cleanup depends on the finalization Boolean irrespective of negative status.

**[D] W04 · WDDM version branch.** V50 tests A+20 bit 2. Q.V1B0 is false at WDDM 2600h. After earlier restrictions 1418d1589 therefore replaces all three selectors with 1 for V50, or 2 when bits 4 and 24 are both set. Mask 240000h finally takes precedence with 1. The prior normalization skips V50. Operation 12h routes through 1400e9cc0 into 14015d530 and bypasses 140df3740 accounting. G.V1F8/V1E8 can further change alignment and size.

**[E/V] S06 · ordinary open and rollback.** 1,320 rows replayed through the Rust miniport with synthetic dxgkrnl and pool operations, matching stock for every result, output state, backing reference count, successful release order, surviving opening and rollback count. Verified no outstanding pool objects after closing and destroying. Permanent tests cover reentrancy at the second lookup, duplicate and foreign closes, inactive teardown, unregistration before close, device sweep, width selection and caller-owned Describe tail. Host release suite 136/136 including 8,193 simultaneous allocations. The device links currently share the adapter spinlock. The backing list uses its own passive mutex. Special associations, internal tokens and exact hardware placement remain under investigation.

**[D] S06 · device locking.** Resolved D.V58/V60 to 1400a96b0/1400a9810 and IAT slots 140e5d9d0/9d8. The outer lock is a device KMUTEX at D+58. Inside it both 140e1bb40 and 140e1bf60 use a separate in-stack queued spinlock at D+50 (140e5d238/240). 14191d61b/627 initializes both. The shared adapter spinlock in the first integration should only protect the adapter registry. 1418c336c sets the release kind before calling Acquire. 1418d3bbe assigns the subresource mode only after registering H on both lists. Preserve these orderings.

**[D] S06 · token service teardown.** REA 1400aa360 → 14193e190 proves E drains residual members under its guarded mutex and releases the RNG outside it. This covers overwritten process tokens and a registered zero. Mode one uses 140e9df88.V08 (14193dff0), invoking BCryptGenRandom before locking. 14191d686 creates an independent mode-one engine in D+48 in addition to the one in M+EE0. Both engines, their consumers and disposal have to be accounted for. The new Open lookup service is separate from both.

**[V] S06 / W04 · ownership checkpoint.** Device insertion now uses the backing mutex, device mutex, then the dedicated queued spinlock. The host trace failed with four of the expected eight events before the change and matches all eight now. Close validates caller values under the passive device mutex before following a pointer. It drops the backing mutex before entering the device removal pair. Release record kind, publication and final mode ordering corrected. All 1,320 replays still match. Eight worker threads exercised 2,064 openings across two devices, unregistered with 16 openings remaining and returned all test pool storage. Windows and host release suites 138/138. Guest validate_all.ps1 6/6 including ABI 9, core 176, GSP configuration 10, queue 15, roots 11. Largest image frame 952 bytes, existing LNK4216 warning. No driver loaded or benchmarked.

Retained safety distinctions include a transient backing pin covering validation, nonpaged tracking nodes, checking membership before following returned pointers, and no write past a zero-element list. Still open are special/resource paths and observers, private identity lifetime, registration side effects beyond ordinary links, exact page provider inputs, alternate layouts, height sources, secondary/display fields and measurements on hardware. No general allocation-parity claim.

**[D] W02 · retry configuration and interval.** 1401b7546 uses RmGspBootRetryAttempts (default four, one on the special platforms), RmGspBootInitialShift and RmGspScanWprEndMargin. The token obtained through 1401063a0 spans attempts. Only an eligible S+778 failure advances the counter. Terminal failure dispatches through S+808. 1401b9510 derives a microsecond timeout from G+216C and inherits clock flags from G+217C. The unconditional PCI retry in StartDevice lacks these predicates, and the evidence does not yet establish a reset or DMA quiescence guarantee. Trace concrete receivers before altering hardware behavior.

**[D/E] W04 · page policy and control replay.** The public 38h-byte service 140415780 uses offset 4 and 34h as the attribute pair, 8 as flags. The low-level command input and WDDM fields are distinct. 1400190c0 returns 8000h, 14001ae90 returns 1000h. 1400f6b1c copies GPU+AA2 from argument two +1A8. With emulated MMU inputs, size 4097 produced 8192, 65536 and 2097152 in three explicit modes. Generated 16,000 raw normalization cases, 16,000 alignment cases and 4,096 public controls. The latter use injected object lookup, allocation faults and a synthetic second-stage provider. No hardware measurement.

**[E/V] W04 · public control missing.** Before changes, dispatch_rm_control for 20801342h returned 56h on 4,096/4,096 synthetic descriptors. 140415780 → 1403f2c50 with stock 140307010, 1409faaf0 and injected lookup, allocation and second-stage services returned success 1,101 times, 1Fh 1,482 times, 51h 1,054 times and 40h 459 times. Type validation precedes two fallible allocations. Normalizer refusal becomes 40h. The final provider receives bit 28 temporarily, and its failure can still publish attributes and kind. The P+18 field is written even on the P+4 mask 20000h branch via 1403f2fc3. P+20 has a separate predicate. Reproduce the entire buffer including slack.

**[D/E/V] W04 · RM sizing and concrete dispatch.** Rust matches all 16,000 normalizer and 16,000 alignment trials, plus 4,096 payloads (all 56 bytes including padding) with injected last provider. The injected provider is now being replaced in the oracle. Emulating 1417b2800 at GB202 selector 41h, roles 0/1/2, gives X+170=1409faaf0, +1B0=14018e110, +1B8=1409fb780 and +1D0=1409fbf10. The last two slots are easy to misidentify from truncated lists of stores. Both property queries 1 and 5 test kinds 8..14. 140305bf0 makes a third, C0h-byte allocation. With that real pass and the real 1406e31f0 and 1403d8d40, an uncompressed type-1 auto request for 4097 bytes can return kind 6 and secondary 5. Bit 10 of original primary causes 1Fh after writing the normalized primary and kind zero. No external control or WDDM integration proven yet.

**[D/E] W02 · class selection.** 1400f647e explicitly supplies G+2308 to 1401b6d90. The 1417a8d70 candidate has inconsistent method argument contracts. The 140642380 initializer with selector 41h and role 1 instead assigns 1409581c0/140956fa0/140958730 for +770/778/780, 140957f20 for +7E8, 140955430 for +808, 140006210 for +878 and 140957820 for +888. Roles 0 and 2 give different tables. Require constructor lineage and hardware predicates before using these results.

**[D/E] W04 and W02 · constructor lineage.** 140121340/610 pass destination fields G+2230/2308 with class IDs 22AD47h and 311D4Eh respectively into 140122310. Class descriptors 140f25250 and 140f15af0 show sizes CD8h and 6A7A8h and constructor thunks 1417b22d0 and 1406420c0. 140643efa calls 140642380. 1400f647e consumes G+2308. 140956fa0 performs boot orchestration, +808=140955430 processes failures and checks health, and +780=140958730 separately delegates to the embedded engine. A health predicate alone does not establish a safe halt.

**[D/E] W04 · compression query.** 1417b22e0 at selector 41h initializes X+2E6/+2E7/+398 to zero. 140305659/140305a06 access RMForcePteKind and RMDisableCompressiblePteKinds. A 22,000-case control replay now executes 140305bf0, 1406e31f0, 1403d8d40 and the real HAL slots for one synthetic GPU. Lookup, synchronization primitives, configuration, allocator failures and reporting remain supplied. It produced 10,850 successful responses including kinds 6, 7, 8 and 9, also 407 refusals with 56h. Distinguish one failed explicit compression request from optional compression being dropped.

**[E/V] W04 · single-GPU query.** Rust matched status and all 56 output bytes across all 22,000 stock-code trials, including 5,069 × 1Fh, 4,060 × 51h, 1,614 × 40h and 407 × 56h. Synthetic services and scope as above. This verifies the tested algorithm in isolation. The public control dispatcher, production input providers and allocation callback still need integration.

**[D/E] W02 · stop and retry predicates.** 140643e9c → 141764a40 → 141764ad0 sets E+538 (S+650) to 1406e8460, E+4C8 to 1406e7810 on selector 41h, role 1. The stop delegate polls the 388h read for bit 4, using the G+2168 timer and checking for status 65h. 140576510 temporarily swaps the interval at +216C and restores it. Its 30,000,000 literal cannot establish the default. Class 7FAFF1h at G+2228 resolves via 140f250b8 → 1417b0ec0 → 1417b1fc0 → 1417b1020, with +270 = 1409f68c0 at selector 41h in each tested role. Neither the constructor nor the predicate establishes release of all DMA.

**[D/E] W04 · source of Z.** 1406a4ae4 → 1403dbd00 allocates and clears 28h bytes, assigns C+2D0 and calls C+198. Allocation failure gives 1Ah. A failed provider frees and clears the field. At selector 41h the 1417b1020 table gives 1403dada0 which calls the G+4650 interface slot 38h with G+461C, G+4624, command 20800A1Ch and that 28h-byte record. No equivalent startup query or cached reply found in the port. Trace the interface and its ownership before connecting the caller. The WDDM paths 14193a4f1 and 1419ab846 initialize opposite values at adapter+4768 before passing adapter+45C0 to 1400f3d10. Preserve this distinction when resolving G+AA2.

**[D] W02 · stop suppression.** 1404a9220 requires G+5796, requests mode 0Ch × 10h at 1404a925b and unconditionally sets S+69ED3 and +69ED5 after that call, even if the stop status is nonzero. Zeroing or recycling this memory on a failed stop would conflate suppression with completion.

**[D] W02 · polling and token lifetime.** 1401063a0 → 140104bb0 intersects an ordered mask with availability, checks owner and order and rolls partial acquisition back. 10006h can become success with a zero token. Successful acquisition alone is insufficient for outer retry. 140119de0 allows one final predicate check at expiry (65h), distinct from the 140648760 inner wait for 14095bd50 and the 1401b9510 wait for completion 10005h. 140955430 can set S+69ED3 on record errors. 1401b9cb0 owns C000h scratch across the launch and releases it on allocated exits. 140956fa0 has both an alternate dependency and ordinary dispatch through multiple methods, including 140956700. Resolve the actual GB202 branch before equating mailbox polling with a successful start.

**[D/E] W04 · native page and transport inputs.** The native +E8 service 14193a2e0 on table 140e98a20 writes W+4768=0. 1400f6010 → 14010a310 → 14010a608 passes W+45C0 to 1400f6ad0. This suppresses G+AA2 automatic 2 MiB preference on the ordinary path unless modified in between. Explicit page selection and later WDDM promotion are independent. The other initializer 1419ab750 sets it to one. For C+198, 1417b1020 at selector 41h assigns 1403dada0 for roles 0/1 but 1409f66d0 for role 2. 140126396 first installs 14011f6c0. 140648ba8 installs 1402fd810 only for !G[F80] && G[F81]. That path uses control 4Ch with context, metadata and possible local handling. The miniport still needs the correct internal handles, context flags and routing before issuing this on hardware.

**[D/E] W02 · physical stop probe.** The embedded reader computes E+5C8 base plus offset, then calls 14012e5f0. The retry gate's C+270 reads G+6A0(G) + 3814h bit 16. The stop probe uses a separate register and the G+2168 timer. 140119c80 short-circuits on four GPU flags, and 14011a100 may scale the duration twice. Keep stop, retry gating and proof of DMA quiescence independent.

**[D/E] W02 · boot transition reads.** Running 14175ac80, 14175ced0 and 1417579f0 at architecture 41h and role 1 assigns G+500/508/510/518 = 140687660/7590/7560/75c0 (same 14068 prefix), G+558 = 1402845c0 and G+6A0 = 140678e10 (820000h). Thus C+270 tests bit 16 at 823814h in this configuration. 140956bd4 checks MAILBOX0 for zero **before** comparing the translated address. The current poller can read MAILBOX1 and reject release for a zero low address. At 14095746e even a satisfied poll leads to separate scratch, MAILBOX0, OS write and ACTIVE checks. The predicate by itself cannot determine the return code. Resolve the active branch and exact order before editing.

**[E/V] W04 · provider lifetime and offline validation.** Replayed the stock 1403dbd00 initializer with real role-1 dispatch through 1403dada0 into an injected control interface. Observed a zeroed 40-byte input, supplied distinct handles 2100h and 22h, success retaining the complete reply, failed acquisition 1Ah and failures 56h/65h/51h all leaving the slot empty. The Rust load helper returns the retained owner on success and drops a failed owner. It does not expose temporary C+2D0 during initialization. The later 1403da600 consumer checks bytes 0 and 2 separately. No values from synthetic data are installed in production. Five regression tests, host clean build, Windows validate_all.ps1 6/6 and 138 release callbacks passed. Largest frame 952 bytes, LNK4216 remains. No live inference or game measurement.

**[D/E] W02 · second read matters.** 140956b90 excludes a matching nonzero mailbox pair then samples F4h, ignoring lockdown for changed nonzero mailbox0. The caller 14095746e reads scratch 14DCh and independently samples mailbox0 again. A scratch error or inactive CPU rereads scratch via 1406875c0. Changed nonzero mailbox0 on the second read goes directly to 55h. On zero it writes [S+AE8]+1Ch to Falcon OS, then tests bit 7. The port grants 200 ms grace, conflates initial detection with error and writes zero unconditionally. 140119de0 also permits a final sample after timeout. Resolve boot fields and the actual dependency G+2748 / +22F8 / +2758 before changing startup. S+7B8 is not a binding for [G+22F8]+7B8.
