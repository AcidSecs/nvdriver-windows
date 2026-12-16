# RTX 5090 driver parity plan

## 1. The 403 measured ranges

**4,673 of 52,728 reply bytes differed in 403 disjoint runs.** This is one fixed private adapter query on one GB202. The plan starts with every changed range, then follows the producing code. A difference can be a missing operation, a legitimate local identity, a volatile sample or a different policy. Closing a range means explaining and testing the behavior. Copying the observed values would invalidate the comparison.

Baseline on 2026-12-16, x64 Windows guest, MTT 1920×1080. NVIDIA 32.0.16.2101 (621.01) and [nvdriver-windows 20.0.16.2467](https://github.com/nvdriver/nvdriver-windows/tree/87b0d5c2f1aa2bb060c30740a173f93bfe40c58d) ran on the same physical RTX 5090 on separate boots. The [paired probe](tools/observe_private.md#compare-the-same-full-nvdx-query-across-boots) sent each driver an independently built KMT type 0 NVDX request of size `0xcdf8` with input flag `+0x14` clear. Both calls succeeded. The reference stayed in a pipe and host RAM across the change of driver. The ledger retains differences and aggregate coverage. It contains no complete replies, personal identifiers or vendor payloads.

[Writer map](#writer-map-and-decisions) · [Scheduler](#2-scheduler-architecture) · [Submission](#3-command-submission) · [Synchronization](#4-synchronization-and-recovery) · [Power](#5-power-management) · [Whole-driver sweep](#6-whole-driver-sweep) · [Verification order](#verification-order) · [Evidence and maintenance](#7-evidence-and-maintenance)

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
| <a id="a13"></a>A13 | 094–107 | 31 | Provider snapshot | **Derived, unresolved object.** `1419573d9` uses virtual slot +2e8, temporary size 0x220. Bytes from temporary +c span 0x214 bytes at +710b. Identify the concrete provider and compare success, failure and tail clearing before naming fields. |
| <a id="a14"></a>A14 | 108 | 5 | RM query before node list | **Derived.** RM 20800102, length 0x244 at `141957824`. Stores from +8/+10 at `14195786b–875` precede the node table. B108 straddles the two output words. Verify the alternate cached QWORD at adapter+21130 selected at `14195775e–79e` by global bit 2, +14 and virtual +2a8. |
| <a id="a15"></a>A15 | 109–164 | 56 | Scheduler rows | **Observed, mode dependent.** `1419442a0` and `141957885–8ab` publish 0x28-byte rows at +7327. 56 runs include ordinal shifts. Separate membership, order and per-ID data. Check all 31 slots including zeros (S01–S04). |
| <a id="a16"></a>A16 | 165 | 1 | Node count | **Observed.** Count at +77ff is 17 versus 5. An additional stock configuration exposes 21. Require consistency across public counts, ordinal mapping, attachments, engine groups and the actual queue bound to each context. |
| <a id="a17"></a>A17 | 166–172 | 15 | Post-topology records | **Open provider.** `1419578d7` sends +7803 to a virtual +288 method after the +1e8 lookup. Resolve the implementation and its valid length. Check each of the seven runs before assuming these records describe engines. |
| <a id="a18"></a>A18 | 173–174 | 2 | Conditional flags | **Derived, conditional.** `14195791d–9db` initializes +7c53/+7c57 and then changes flags using +ccc8/+cccc and the +7c5b record. Trace both branches and final bit composition. |
| <a id="a19"></a>A19 | 175 | 2 | Caller identity | **Explained for this sample.** `141975c54` stamps the caller PID. Both installed drivers returned their own. Port fills the empty-table case. Stock can choose four 0x34-byte entries from 41 candidates. Exercise exact, missing, default PID 4, nonempty and teardown cases independently. |
| <a id="a20"></a>A20 | 176 | 1 | Process policy | **Open policy.** +7d47 is outside the process slots. Trace the bit-zero condition near `141975c83` and its owner. Preserve it when rebuilding A19. Verify this byte independently of the caller PID. |
| <a id="a21"></a>A21 | 177–209 | 195 | Enumerated records | **Derived, missing expansion.** At `141957a70–a88` each of up to 16 destinations at +7d4b, stride 0x210, takes its key from +9e5b+i×0xf8 then invokes virtual +d10. Test partial failure with continued enumeration. |
| <a id="a22"></a>A22 | 210–244 | 93 | Source enumeration | **Derived, missing enumeration.** `1419579e7–ad0` selects by +add7 or virtual +1d8. Virtual +990 fills +9e4b, stride 0xf8, with count at +adcb. Resolve adjacent +adcf separately. Test null, 0/1/16/17 and final +d20 call with +addb even at zero count. |
| <a id="a23"></a>A23 | 245–340 | 96 | Text slot | **Derived, likely local text.** 96 single-byte runs at two-byte spacing. `1419566e4` uses adapter+4570 with capacity 260, limit 259. Identify whose text this is. Verify termination and truncation without recording local strings. |
| <a id="a24"></a>A24 | 341–343 | 8 | Memory sizes | **Derived, distinct sizes.** `141956cd6/d97/daf` writes +b968, +b970, +b980. The third uses adapter+d548 plus one. Port uses 32607 MiB twice and omits the third. Trace reservation and segment policies, compare in bytes and keep the matching +b978 aperture control. |
| <a id="a25"></a>A25 | 344 | 1 | Version | **Explained source, policy open.** `1419571f0` reports 62101. Port explicitly targets 62147 at +bcc0. Check consistency with its companion interface and matched-version UMD before classifying this as a defect. |
| <a id="a26"></a>A26 | 345–347 | 7 | Truncated sizes | **Derived, dependent.** `141957052–075` projects the low DWORDs of A24 into +bcc4, +bcc8 and +bcd0. Port writes nearby +bccc from the aperture budget. Test truncation across 4 GiB boundaries after A24. |
| <a id="a27"></a>A27 | 348–350 | 3 | Address and size fields | **Derived.** +bce0/+bce4 come from adapter+3b58/+3b5c at `14195757e/58b`. Capability second QWORD bit 14 gates the power of two at +bcd8 (`141957083–09e`). Verify shift input, bit width and disabled case. |
| <a id="a28"></a>A28 | 351 | 2 | Cached length | **Derived, missing length.** `14195737b` publishes the cached length. Two changed bytes agree with 0x0f9e. Test absent, allocation failure, retrieval failure and oversize paths along with A29. |
| <a id="a29"></a>A29 | 352–392 | 3,950 | Cached payload | **Derived, missing data.** B352–392 are 3,950 bytes in a single 3,998-byte capacity at +bcec. The changed positions match the nonzero mask of descriptor zero exactly. See the bounded-copy analysis below. Establish supported ownership independently. |
| <a id="a30"></a>A30 | 393–394 | 2 | Late overrides | **Derived, order sensitive.** `141957221` stores virtual +3f8 result at +cc8c. `14195713a` sets +cc90 to 1. The full path clears +cc8c for adapter types 4/5 at `141952252–28d`. Verify the observed adapter type and final value. |
| <a id="a31"></a>A31 | 395 | 2 | Adapter identity | **Explained for this sample.** `141957738` stores the adapter LUID at +ccac. Both match local enumeration. Test stable binding within a boot and remapping across adapter lifetimes. |
| <a id="a32"></a>A32 | 396–397 | 2 | Adapter flags | **Observed conflict with source comment.** `1419564e6–526` uses second capability QWORD bit 4 for +ccd4, with adapter+1224a additionally required for +ccd8. Port writes zero for single GB202 based on older observations. Recheck under both scheduler modes and trace the upstream capability. |
| <a id="a33"></a>A33 | 398–399 | 4 | Global settings | **Open semantics.** `141957b74/b81` copy globals to +cdb8/+cdbc. Locate initialization and version or policy selection, then test each word separately. |
| <a id="a34"></a>A34 | 400–402 | 5 | Wide fields | **Derived.** +cdd0 from segment manager +1e8 then +230, +cdd8/+cde0 from adapter+d010/+3c88 at `1419563c6–3e2`. B400 begins inside a QWORD. Reconcile the first value with +b988 arithmetic at `141956e41–e5b`. |
| <a id="a35"></a>A35 | 403 | 1 | Final selector | **Derived, late overwrite.** At `141957bca–c68` the preliminary OS decision is replaced. +1224a clear yields 0, enabled yields 2 for +d564 ≥ 0x2900 or nonzero +be6e, otherwise 1. Test the whole truth table and compare with A32. |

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
| C09 | Root size `141881300` uses +1f0 service +30, initially zero. [Port](kernel-wddm/src/dxgk.rs#L3672) computes max(4096, 8 × PTE count) and returns 4096 for missing input. SetRoot `141888f10` uses service +28, then context +98(0) and +234 bit 2 on failed dispatch. [Port](kernel-wddm/src/dxgk.rs#L4357) installs private PDEs, disables the channel and withdraws the root on failed setup | Compare requested geometry, offset, segment, process and context binding, translation, invalidate completion, failed rebind and later submission eligibility. Include an early exit before the failure handler. |
| C10 | BuildPagingBuffer `14187a710 → 140e26cd0 → 14194ac50` checks +128 and +1f0, suppresses many negative results, preserves C01E0001/C01E0102. [Port](kernel-wddm/src/dxgk.rs#L5162) returns mapped errors. See [operation decoder](src/nvidia/src/wddm_state.rs#L844) | Compare every selected opcode, including unchanged output, cursor, private size, multipass restart, not-supported cases, sparse mappings, transfer, fill, discard, eviction and TLB acknowledgement. |
| C11 | Stock `141994f47` continues an unaligned cursor. `140e3802b–0bf` handles absolute and offset descriptors and distinct marker types 7/8. Port tracks bounded batches by identity and submitted span | Verify appended, split, empty, interleaved, discarded and replaced buffers, zero build GPUVA, cursor deltas and exact backing data. Preserve 2457's passing zero-fill case. |
| C12 | `1419832b1`, `141923ef0` and `140e3c750` resolve device-local parent and redirect before selecting role. `14197fb80` and `141983820` distinguish primary, producer and indexed children. [Port GR setup](kernel-wddm/src/hw_exec.rs#L887) has explicit sibling roles | Compare class, RM owner, VA space, channel group, engine, copy partner, context buffers, promotion and initial methods in order. Repeat create/destroy with parent absent, reused IDs and failed child allocation. Current completeness open. |
| C13 | Indexed `140e58bd0–140e59c88` follows conditional previous and extra serials, inclusive prefix, per-index ranges, optional additional channel at `140e595ad` and producer return. [Port](kernel-wddm/src/hw_exec.rs#L2861) splits prefix and setup, tracks a producer and stages a bounded group | Match roles, addresses by allocation and offset, each GP length, flags, waiting NOP, alternate channel and empty ranges. Resolve the extra channel's identity and finalization. Include single, multi and maximum supported lists. |
| C14 | `140e30097`, `140e303bf`, `140e59525` distinguish single spare-slot and bulk exact-fit admission. [Port](src/nvidia/src/wddm_state.rs#L516) requires strictly more free slots than requested. [Readiness](kernel-wddm/src/hw_exec.rs#L321) also requires retired pushbuffer storage | Test equality, one less, wrap, initial all-ones progress, stale read and delayed retirement. Measure stalls separately from corruption. Require a lifetime proof before relaxing admission. |
| C15 | `140e30130` and `140e2fe60` split, append, order stores, publish changed PUT, conditionally read back and ring a submission token. Producer release precedes descriptor and main acquires. [Port staging](kernel-wddm/src/hw_exec.rs#L2626) and [publication](kernel-wddm/src/hw_exec.rs#L2793) separate phases | Compare payload visibility, ordering, PUT, readback condition, token source and first GPU progress per lane. Test unchanged PUT, split at 0xfffffc, concurrent queues and rollback before first publication. |
| C16 | C02 has a finite deferred queue and a [single consumer](kernel-wddm/src/dxgk.rs#L4063). Full enqueue returns C000009A. A delayed head can retain a per-node cap and block later work. Stock admission and retry policy for the same workload remains open | Compare enqueue, reserve, retry, release and callback times for two independent nodes and a saturated lane. Every accepted request must retire once or have an explicit cancellation/reset disposition. Include teardown while queued. |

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
| Y12 | QueryDependentEngineGroup `141884820` obtains +378 then +30. QueryEngineStatus `1418849c0` guards +378 then +38 and can absorb failures | [Port](kernel-wddm/src/dxgk.rs#L2579) supplies a self-only group and writes responsive. Derive real dependency closure and progress checks. Test sibling stall, unrelated work, invalid engine and recovery with the complete 64-bit mask. |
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
| P09 | States 2–5 at `14194c636–8f6` notify subsystems, use +118 → `140dfafb0` to conditionally invoke `1400e56d0` and clear bit 3, then commit state **before** the lower operation. State 6 at `14194c8fb` commits **after** it | Verify drain, memory preservation, prior-state consistency and failure behavior independently for each transition. Internal fields +1990 through +19a0 select the lower codes. Their initialized values need proof. |
| P10 | Generic +1c0 → `1418973c0` checks +c2c mask 0x60 and calls `1400e7310` with selected code, +4618 and +254. Lower codes 1, 2/8, 4/400, 10 and 200 take different restoration or suspension branches. Additional codes reach conditional 730295. A false lower result can still yield dispatcher success | Separate state publication, acknowledgement and physical completion. Follow `14012cfa0`, `14012cee0`, `14012c5a0`, `140123190`, `1400f8280` and `14012c500` through the active GB202 branch. Record outstanding synchronization and failure without assuming rollback. |
| P11 | With manager +ba8, +1181 set and mode 7–10, `140de5290` can replace the generic operation. Conditional 2080133b then 2080270d per selected target, completion checks and recovery through `141891f40` | Establish effective mode, target set, firmware result and cleanup. The separate 2080240b branch in `140e414a0` has additional gates. Activation is unproved. |
| P12 | Stable power `141889250` checks adapter and global `1413bbca0`. Enable `14194b8f0` and disable `14194b740` use 2080206f through `140e33f10` per target. Enable sets +be6c first and clears on failure. Disable clears after success. Both stop at first failure | [SetStablePowerState](kernel-wddm/src/dxgk.rs#L6699) is empty. Model enable/disable, idempotence, partial failure and adapter teardown. Track the resulting policy and steady-state clocks separately from the request. |
| P13 | `14194b210` queries system power source, propagates to +ba8 and issues 2080205b per target, continuing after individual failures | No comparable propagation found on the inspected port route. Compare AC/battery/unknown with equivalent firmware and board policy in a model, including failed source query and multiple targets. |
| P14 | NotifyAcpiEvent `14197b470 → 14189c2e0` filters and normalizes through `141898a30/14189c3a0`. Type 2 events 1 and 4 can reach +5d0, ef reaches +5d8, type 3 event 77 reaches +5b0. Failure can preserve caller flags | [Port](kernel-wddm/src/dxgk.rs#L6701) clears supplied flags and returns success. Trace consumed events, source changes, wake, child/topology and thermal notifications. Resolve type 1 table separately. |
| P15 | QAI 6 `141955880` starts at zero and conditionally initializes the manager, then queries dynamic count. QAI 7 `1419555e0` clears 0x150 bytes. Disabled success differs from enabled low-16-bit index validation and copy from entry +58 | [Port](kernel-wddm/src/dxgk.rs#L2736) advertises zero and always rejects component info. Check predicate `140df8260`, count, descriptor contents, invalid index, absent provider and initialization failure. Stock active component count is unknown. |
| P16 | SetPowerComponentFState `140e49070 → 140e2ea70` gates on capability and manager, bounds index, checks signed state below 2, calls +48. Internal unsupported can become C000000D | Missing callback. Verify capability-disabled, invalid index, F0/F1 and backend status handling. Check component activity around queue work and idle. |
| P17 | PowerRuntimeControlRequest `14197b9c0 → 1418afd00` uses the same manager. Three GUIDs at `140e792e0/f0/d0` select +18(1) after predicate, +28 or +20. Unknown can succeed without dispatch. Missing manager yields C000009A | Missing callback. Identify GUID contracts and compare enabled/disabled side effects, output length and no-write success. |
| P18 | SetPowerPState `14197cc40` has diagnostics and unconditional success in this image | Missing registration. Keep distinct from P12 and device transitions. Follow real clock governor inputs, client activity, requested versus effective P-state, idle timeout, firmware policy, limits, thermal response and throttling. Direct governor equivalence remains open. |

### Prove physical behavior

1. For each installed driver record board, VBIOS, firmware, OS power plan, effective scheduling mode, display, ambient/starting temperature and workload. Hold clocks and limits at the same normal policy for both. Store the origin, unit, sample age and availability for every observable.
2. Align an idle baseline, workload start, sustained GPU load, queue starvation, idle return and ordinary resume with the WDDM and RM timeline. Use independent read-only telemetry where available. Correlate engine activity, actual clock domains, performance state, board power, temperatures, throttle reasons and completion latency. Treat data coming from the port's own fixed responses as synthetic.
3. Bound measurement overhead with instrumentation-off controls. Compare distributions and transition delays over repeated runs. If physical clocks or residency are unavailable, mark them unobserved. A successful command or a different FPS cannot establish a power transition.

## 6. Whole-driver sweep

**Scope and current limit** — the object of this inventory is the Windows 621.01 x64 KMD and the matching 2467 checkout. The same UMD, OS and firmware are external participants. Preserve the actual UMD and firmware identities in every run. Other releases, TCC, GPUs and OS builds need separate evidence. Tables below cover the indexed interfaces. Full semantic comparison of all reachable behavior is still open. Linked 621.47 and 582.78 studies are leads only. Re-establish every such comparison on 621.01.

[Callback matrix](#callback-matrix) · [Constant callbacks](#constant-callbacks) · [Stock-only callbacks](#stock-only-callbacks) · [Adapter queries](#adapter-queries) · [Escape inventory](#escape-inventory) · [Remaining work](#remaining-work-by-subsystem) · [Verification order](#verification-order)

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
| 3b8 / 3e0 / 3f0 | Timings via +170 at `14188adcd`, detect via +78 at `14187f889`, pre-start exchange via +68 at `14188049a` | Compare mode propagation, connection events, pre-start data, source and target states. |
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

- **[O] / [VM]** denote previously observed stock or guest behavior. **[A] / [D]** denote artifact metadata, source and instruction analysis. **[V]** denotes offline validation. **Open** denotes unverified behavior. No new driver load, physical test or performance result is claimed for this document.
- Guest Codex used the read-only REA PE unwind inspector on the Windows DriverStore image. Preferred x64 VAs in this plan use base `0x140000000`. Stock size 102,231,272 bytes, SHA-256 `3f8d33495cabeb2fa11ebdcf0b12705e9ccfb4e53005324bcd86e9dea8ba2ab4`. Identity and boundaries come from REA. Control flow derives from disassembly of the matching image and comparison with pinned Rust sources. A call target alone cannot prove an effect inside firmware.
- Port 2467 signed SYS SHA-256 `ebfc3b84573c348a78c5c23ec8abad8c1c1afc973f81aad518d46ccce6bdb085` per [installed evidence](analysis/closed-driver-621/wddm-submission-audit.md#installed-build-2467). Source links refer to the checkout pinned in section 1. Keep the source revision and deployed binary identity separate.
- Baseline differences-only file `privatePeer467.diff` SHA-256 `db683ef723ca0ddbd1afe41fc3397ee3470bb68fb018b88281b3869b0dcec9ee`. The range ledger is self-contained. For each input expand a single offset to one byte, use exclusive ends for spans, reject overlap, and merge adjacency. Count intersections with T, Q, N and R independently. Reproduction instructions are in [the observer guide](tools/observe_private.md#compare-the-same-full-nvdx-query-across-boots).
- **[V] Checks for this inventory** — re-expand all B rows, require exact equality with the paired mask, verify all four overlap counts per row, group totals and links, compare each of the 192 slots to the callback CSV and current Rust bodies, and reconcile all 666 nonzero escape IDs. Those checks establish inventory integrity. The semantic tests in this plan remain to be run.

**When another difference appears**, append it here immediately. Use its existing key where possible, such as a B range, subsystem row, callback offset, query type, escape ID or image RVA. Give a new run its own sample key. Preserve older evidence and link related keys. Record the first divergent operation before adding secondary effects. Closure requires repeat evidence, including a negative case, or an explicit documented reason the behavior should differ.

| Run and key | Mode and preconditions | Stock VA and action | Port source and action | First different input, result or effect | Evidence and confidence | Related keys and owner | Next test or closure proof |
|---|---|---|---|---|---|---|---|
| 2467 · Y01 | Interrupt state 0 on V2/V3 | `14187c41f / 14187c8ad` passes enable | [Rust](kernel-wddm/src/dxgk.rs#L2537) passes disable | Boolean argument reverses the request | [A/D] WDK and both implementations | Y02–04, interrupt control | Open. Exercise enable/disable and source selection, then observe delivery where negotiated. |
