# Linux Wine Launch Findings

Date: 2026-07-31

This report records the current Linux experiment for launching the standalone
TFT PBE frontend. It is evidence for future implementation work, not a claim
that Linux is a supported product target yet.

## Result

### Causality priority (2026-10-11)

The user challenged the causal basis of the COW work. No evidence currently links the reproduced image-COW discrepancy to TFT's failure. Ordinary COW plus its WPM correction passed conformance tests but did not remove the Live critical-error window. The image candidate remains frozen, unbuilt and uninstalled. Further work now prioritizes the actual TFT failure path before selecting another Wine correction.

Earlier authenticated diagnostics observed e056474e at delivery to a client VEH, not its originating call or condition. The latest diagnostic-free run establishes only the error window; it cannot inherit the older exception code. A temporary opt-in kernelbase-only RaiseException caller marker has passed small x64/x86 offline invariance, output-bound and caller-RVA checks. It records no exception payload or stack bytes. The one120s current Live observation completed122.66s with Current health, normal authorization/handoff and the same critical-error window. It emitted one marker: e056474e, flags1, four parameters, main-module caller return RVA0xcab9b8b (Wine thread0134), matching the public executable's call at RVA0xcab9b89. This establishes an explicit application software raise before the dialog, not its initiating condition or a causal Wine defect; earlier hardware faults were not measured. No exception payload or private state was inspected. Cleanup left zero owned Wine processes. Temporary diagnostic source/parser and original installed kernelbase binaries were restored byte-exact while idle. Image-COW remains inactive. A second bounded observation captured one physical return continuation at main RVA0xcba17c9, immediately after an indirect CALL and at a public INT29 instruction. This was a sampled return location, not an observed executed fast-fail or a proven source-level caller. No ordinary API failure branch was found. The same critical-error window remained; all temporary diagnostics were again restored exactly and cleanup left zero owned Wine processes.


### Ordinary copy-on-write conformance baseline (2026-10-11)

After the negative path observation and complete diagnostic rollback, a separate
existing Wine test expectation was isolated offline. On unchanged upstream11.19,
both x64/x86 ordinary FILE_MAP_COPY views retain incorrect PAGE_WRITECOPY Protect
and unsplit regions after writing one middle page; bytes remain private. A second
case maps FILE_MAP_WRITE then changes to PAGE_WRITECOPY: the write incorrectly
changes both the second view and backing file. A third case confirms READONLY
reprotection merges regions correctly, but returning to WRITECOPY loses the native
dirty-page effective READWRITE distinction. Full byte/metadata checks use owned
synthetic3page files; no image/BSS/Shared/share-count assertions. Cleanup0 owners0.
Microsoft Memory Protection Constants/MapViewOfFile and upstream kernel32 virtual
tests provide the independent oracle. This is a genuine ordinary Wine gap, not
evidence of TFT causality. Scoped candidate r4 built and passed all three frozen
transition cases on x64/x86, including actual shared-map byte isolation. The I/O
fixture confirms the corrected read-output transition and preserved one-page
writewatch completion. Full virtual suites have zero ordinary failures and265
newly passing todo assertions per architecture; rawexit255 reflects stale todo
annotations. Concurrent512-iteration exercise also passes (not deterministic
interleaving proof). This candidate uses real populated private-page replacement,
not fabricated query bits; image mappings and protected checks are unchanged.

Live comparison is held: r4 introduced a fresh-WC WriteProcessMemory transport
failure299/0bytes. A reviewed bounded internal system-APC extension now prepares
actual private backing in the target under PROCESS_VM_WRITE before the existing
server write. No permission override or extra rights; source validation precedes
preparation. Its native build and idempotent normal protocol generation pass
(protocol962->963). The paired ntdll+wineserver candidate is installed. Frozen
self/remote/suspended/VM_WRITE-only tests pass on x64/x86, including private backing
isolation, zero/source-invalid/denied-rights/read-only/no-access controls. r4 failed
the fresh-page writes; this extension fixes them without granting permissions.
Both final virtual suites complete with zero ordinary failures and the same265
newly passing todo assertions each. One authenticated120s Live comparison then
completed122.4s: Current0, normal handoff, still the known critical-error window,
not a frontend. Cleanup leaves zero Wine owners; one empty placeholder quarantined
unread. The ordinary correction did not fix startup. Complete local candidate patch
and exact rollback artifacts remain under /tmp/opencode; no product promotion.
Next work is source-only review of genuine image WRITECOPY semantics and safe
loader ordering, not an authorized image patch or unchanged Live retry.

The complete upstream kernel32 virtual suites also passed on the unchanged
control: x64 30964 checks/140 todos, x86 31529 checks/147 todos, zero failures or
skips in either parent; children passed, cleanup0. A frozen I/O fixture reproduces
the missing effective-protection transition after a synchronous ReadFile into WC,
while target bytes, second view and backing file remain correct. A pending-pipe
short read after writewatch reset watches exactly one page, as upstream expects.
EOF, invalid-handle and same-process WriteProcessMemory results are recorded as
observations only, without a new native oracle. Both architectures agree.
Fixture-only constants:3 pages,32-byte payload,5s pipe waits; no production limits
changed. No candidate runtime has been installed as of this control checkpoint.

### Live path contract and bounded outcome diagnostic (2026-10-11)

The separate nested KWin session was revalidated; no desktop fallback was used.
A source-only ownership review found no current launcher invariant requiring
precreated integration/session directories, so no directory workaround was added.
A synthetic offline test on the upstream11.19 control confirmed expected Unix-path
behavior: with absent immediate parent, normalized raw paths depend on current
C:/Z: drive; after parent creation, raw and explicit mapped I/O both succeed.
All28 retained nonce files were independently verified at their exact owned host
locations and bytes. Fresh-prefix cleanup completed with zero owned processes.
This is not a reproduced Wine bug or evidence of TFT startup causality.

Normal Live BR1 verification completed in51.6s: Current, missing/damaged/obsolete0;
release `rls-18.4.0.5663767.Set18FullPC.Shipping.live`, manifest `2DA2C26E53202454`.
Compiled Spatula identity unchanged; all ten public/prefix graphics DLL hashes
still match the prior control. No account/profile/client-log/dump contents read.

One new observation is being prepared, not a startup correction: disabled-default
category-filtered `CreateFileW`/`CreateDirectoryW` return metadata for exact
launcher-derived persistence/integration/sessions paths. No path, filename,
settings, content, handle or credential is emitted. The local kernelbase-only
diagnostic preserves selected API results/LastError, requires three exact roots,
and caps output at128 records/process plus one truncation marker. It does add
diagnostic env-reading/output/timing overhead. Source and privacy-oracle review
passed; incremental two-architecture build passed4.5s and only those two rebuilt
modules were installed while Wine idle. Original source and compiled modules
are retained for rollback. Offline runtime validation PASS: all7 phases,
exact128 results+1truncation, no excluded sentinel output, API/LastError invariant,
cleanup0. One authenticated Live observation completed122.4s: Current0, normal
handoff, diagnostic-control and nested-route equality1, critical-error window,
ZERO matching path-operation records. This gives no required failing file API or
justified path workaround; excluded aliases/direct-NT/other APIs remain unobserved.
Cleanup0, one empty placeholder quarantined unread. Temporary source/harness hook
removed and exact control kernelbase DLL bytes restored; patch preserved as local
evidence only. No fix/release promotion; usable frontend remains unresolved.

Artifacts: `/tmp/opencode/live-path-contract-fixed-20261011.txt`,
`live-path-operation-independent-review-20261011.md`, and
`live-path-operation-source.diff`. Test-only path fixture limits180s boot/30s test/
30s cleanup; normal auth300s and observation120s unchanged. Production behavior
constants changed: none. Diagnostic constants: root limit1023 WCHAR, cap128+1.

### Prior-art Wine SEH review and hardware regressions (2026-10-11)

Following the Wine-SEH working hypothesis, the prior investigation's source,
patches and curated notes were reviewed without reopening authenticated dumps or
using historical client outcomes as a current Live reference. No Wine patch was
justified by that review:

- The current Linux signal image includes host PKRU, but Wine keeps that raw
  image separate and copies only supported guest components. Prior fault
  destinations `-0x700`/`-0x740` match exception-frame allocation below a null
  incoming stack pointer; they do not demonstrate a raw XSAVE buffer overrun.
- The historical architecture-bit context explanation does not establish a
  segment-restore defect in the current low-bit dispatcher tests.
- Untouched image zero-fill and dirty private `FILE_MAP_COPY` pages are distinct
  contracts. The old mapping-wide Shared override remains unjustified.

Two independently source-reviewed x64 synthetic fixtures passed on unchanged
`install-upstream`, in fresh prefixes routed to nested KWin:

- **384 hardware-context cases:** breakpoint, illegal instruction and owned
  no-access read, each using VEH return or `NtContinue`; register capture/edits,
  nonvolatile GPR/XMM6–15 restoration, ordinary syscall preservation and one owned
  stack canary all passed.
- **64 AVX cases (not skipped):** full YMM6 restored after an owned breakpoint
  even when the handler deliberately cleared its live upper halves. The snapshot
  occurs before an ordinary call; it does not demand volatile upper halves
  survive a syscall.

Both completed with zero failures and prefix cleanup success. These results
close those specific hardware-context/active-AVX coverage gaps, not all SEH or
allocation-safety questions, and do not diagnose or fix Live startup. No Live
retry or Wine source change was made.

Broader existing upstream AMD64 suites then completed on the same unchanged
runtime, each in a new synthetic prefix:

- `exception`: parent **5,414 checks, 64 expected failures, zero unexpected
  failures, two AVX-512 skips**. Debugger-child summaries also had zero unexpected
  failures. The `NtContinue`/`NtContinueEx`, `RtlRestoreContext`, nested-exception
  and collided-unwind blocks have no expected-failure guards and no skipped
  prerequisites in this run.
- `unwind`: **455,166 checks, zero expected or unexpected failures, zero skips**.
  This covers metadata/virtual unwind and function tables, not every possible
  runtime call stack.

Cleanup succeeded after each suite. Known exception-suite failures remain real
coverage/compatibility limits; they must be classified by source rather than
counted as evidence that Live uses those paths. No causal SEH defect or production
patch has been established. The suites used300s/120s outer budgets, completed
normally, and did not require a Wine rebuild.

Source triage found no small justified SEH patch. The extra x64 TEB-linked
handler call is a known difference, but this GCC PE build relies on linked
registrations for Wine's portable exception filters/finally handlers and generated
RPC handlers. Deleting or loosely filtering that fallback would break supported
internal behavior. Special-user APC non-alertable delivery is a separate known
feature gap; ordinary APC unwind tests passed. Neither has a demonstrated current
Live dependency. This review is complete and inconclusive for startup causality;
Wine remains unchanged and no unchanged Live retry is planned.


### Live-only source audits and offline checks (2026-10-10)

The user explicitly excludes PBE as reference; the current investigation and
acceptance target are Live. Previous PBE notes remain historical, not a current
login blocker or proposed comparison.

Same Live release `rls-18.4.0.5663767.Set18FullPC.Shipping.live` / manifest
`2DA2C26E53202454` passed normal-environment deep verification: Current with all
health counts zero. All ten native graphics payload files in the experimental
Live prefix still match their public managed-runtime sources byte-for-byte.
A bare direct-binary verification attempt exited before content phases; Live
verification also performs normal account-region confirmation. The documented
`devenv` invocation succeeded. Neither verification launched TFT.

A new `gpt-6.1-sol` FLS audit found that `kernel32/tests/fiber.c:101–125` expressly
expects NULL / ERROR_INVALID_PARAMETER before setting a valid allocated slot
on a fresh fiber without FLS storage, then successful retrieval after setting it.
This refutes the earlier suspected raw-error discrepancy; the masked wrapper test
remains scoped evidence only. No FLS behavior change or new export was added.
Report: `/tmp/opencode/live-fls-contract-audit.md`.

The runtime review found a reproducible conformance bug in the existing
WRITECOPY workaround: `QueryWorkingSetEx` marked modified private copy-on-write
pages shared. The synthetic x64/x86 mapping test failed on the baseline with
Valid=1, Shared=1, ShareCount=1. Removing only the mapping-wide WRITECOPY OR from
local `ntdll/unix/virtual.c` restored the upstream expression. The incremental
build/install passed; fresh x64/x86 tests then passed with Valid=1, Shared=0,
ShareCount=0. Tracked patch/release recipes remain untouched; the local experiment
is recorded in `build-startup-1119/live-experiment.txt`. This is a verified API
correction, not a TFT startup fix. The bounded same-Live BR1 comparison with the
same prefix, graphics and other patches still reached e056474e and the known
critical-error window (no frontend). Content was Current; cleanup left zero
processes and quarantined one new empty placeholder without reading it. Fixed
output: `/tmp/opencode/live-cow-comparison-fixed-20261010.txt`.

Hardware DXGI/D3D11/D3D12 initialization passed with synthetic input in fresh
prefixes. The matching run used Spatula's documented `devenv` library environment:
one hardware adapter, D3D11 feature11_1 and D3D12 minimum11_0 device creation,
all HRESULT0, cleanup0. A preceding bare-shell run also passed but is not the
matched reference. No graphics version, capabilities or client settings changed.
The smoke test does not cover presentation or the full TFT rendering path.

The next local control removed only the custom PKRU bit9 addition from Wine's
XSTATE supported-feature list. Microsoft's published SDK allowed set omits9;
CPU/XCR0 support alone is not public Windows CONTEXT support. A read-only baseline
also returned populated9 while leaving distinct placeholder bytes untouched in
an owned suspended thread's context, consistent with Wine's YMM-only transport.
This is a local observation, not native Windows PKRU conformance evidence.
After restoring the exact upstream whitelist, the incremental build passed;
x64/x86 XSTATE sizing and noncontinuable exception regressions passed. Real CPU/
XCR0 bit9 remains enabled; public Wine mask is now7 instead of207. No WRPKRU,
SetThreadContext or key-permission changes were made. The same-Live comparison
with COW correction retained still showed e056474e and the critical-error dialog;
cleanup0 and one new empty placeholder quarantined unread. No startup fix.
Details: `/tmp/opencode/live-xstate-experiment.md` and
`/tmp/opencode/live-xstate-comparison-fixed-20261010.txt`.

The investigation metadata code was then fully removed from local Wine, not just
silenced. An independent source review verified unchanged real query bodies,
preserved staging and timer/dbgcore, and no metadata scans/wrappers remaining.
Incremental build passed; x64/x86 loader/query/noncontinuable contracts passed.
Live still reached the critical-error title. At the user's request, a separate
1280x720 nested KWin desktop was opened; the completed120s comparison there also
failed with that title. Cleanup0, one new empty dump placeholder quarantined
unread per run. No exception-code claim for diagnostic-free runs because that
metadata was intentionally removed. Details:
`/tmp/opencode/live-diagnostics-removal.md`,
`/tmp/opencode/live-nested-diagnostics-off-fixed-20261010.txt`.
Future test windows must use the separate KWin instance. Main desktop unchanged.

A further authenticated Live control used upstream Wine11.19 without Staging,
retaining only timer/dbgcore and host build fixes. Exact source transitions were
reviewed against the official tar and checkpointed; a clean separate install and
fresh prefix avoided stale staging modules. No auth/profile state was copied.
The existing object tree was reused incrementally; old runtime remained unchanged.
All six offline groups passed x64/x86 (timer, dbgcore, loader/query,
noncontinuable, COW, XSTATE), as did matched hardware graphics initialization.
Fresh normal Live auth/verify passed Current with zero health counts. The full
120-second test in nested KWin still showed the known critical-error title,
not frontend; cleanup0, one new empty placeholder quarantined unread.
Prefix/auth-session history was an additional variable, not pure staging isolation.
No exception code is inferred for diagnostics-free runs. Details:
`/tmp/opencode/live-upstream-control-execution.md` and
`/tmp/opencode/live-upstream-comparison-fixed-20261010.txt`. Startup unresolved.

Follow-up source and offline checks did not establish another startup fix.
Common-launcher review found no proven orchestration/path defect. The x64 hardware
D3D11 presentation fixture created a window/swapchain and completed60 Present
calls with S_OK, final device-removed reason S_OK, cleanup0; this is not full TFT
rendering validation. Required-import metadata found CEF normally imports missing
`userenv!DeriveAppContainerSidFromAppContainerName`, while shipping delay-imports
CEF. A synthetic x64/x86 DLL loads, then calling that import raises handled
`80000100` with flag1. Wine prints the missing-function message before VEH/SEH,
and the existing fixed Live parser captures it. Completed Live output did not
report this call; no startup-causality claim or speculative SID implementation.
An extra call-marker proposal was cancelled as redundant, without source/parser
edits or another Live launch. SID case/Unicode/error contract needs native evidence.
Details: `/tmp/opencode/live-shared-controls-next.md`. All owned Wine processes0;
nested KWin stays available. No release promoted and no frontend acceptance.

### Live BR1 startup follow-up (2026-10-10)

The 2026-10-09 fast-fail was reproduced in a bounded authorized launcher run.
An unauthenticated shipping-executable probe also failed at the same address,
both in the managed prefix and in separate clean Wine 11.15 and Wine 11.4
Staging prefixes. No existing prefix was opened with a different Wine build.

A targeted debugger probe identified a preceding `EXCEPTION_WINE_STUB`
(`0x80000100`) for **`KERNEL32.dll.SetTimerQueueTimer`**. After detaching, the
normal Wine error output named that unimplemented export before the previously
reported `0xc0000409` at `0x14cd15c3d`. The authorized bootstrap run confirmed
the same sequence without a debugger. This identified a Wine compatibility gap,
but did not establish that it caused the fast-fail. The post-patch result below
shows that implementing this API does not eliminate the unauthenticated probe's
fast-fail. The same address alone does not establish that an authorized launch
would fail for the same condition.

An upstream check on 2026-10-10 found that the current Wine development
`kernel32.spec` still declares `@ stub SetTimerQueueTimer` (last change to that
file: `ef6c413c68f4c6ae877b659e8664fc1c3cb04cfb`). No patch in Wine Staging
revision `11dd86bdfada3c85877b90c765ff9e3af200ddd1` mentions the API. Merely
upgrading to those upstream sources would therefore leave this export
unimplemented. Upstream currently reports Wine 11.19; other changes in newer
Wine may still affect the separate fast-fail; the local 11.19 comparison below
still fails.

The Wine dependency now carries
`wine-patches/0003-kernel32-implement-settimerqueuetimer.patch`, which implements
the six-argument, handle-returning API using the existing `CreateTimerQueueTimer`
implementation. `PreferIo` selects `WT_EXECUTEINIOTHREAD`; otherwise it selects
`WT_EXECUTEDEFAULT`. This creates real timers and retains normal callback,
rescheduling, deletion, and failure behavior, rather than fabricating success
or changing the client's checks. The patch is included in both the Nix and
checksum-pinned release build definitions. Offline regression coverage exercises
default/explicit queues and both callback scheduling modes in x64 and x86 PE
programs.

The x64 regression reproduces the same unimplemented export on the installed
Wine 11.15 runtime, without Riot files or authentication. The release workflow
uses a distinct `wine-11.15-r1` (or later revision) identity for the patched
runtime; it must not replace the existing `wine-11.15` release. Spatula's offline
metadata regression checks that the new revision is not mistaken for the
installed upstream runtime. No patched runtime has been published or promoted
into the managed installation yet.

The Nix Wine 11.15 Staging build completed successfully, and both x64 and x86
offline timer regressions passed. The tests include the documented rule that an
expired one-shot cannot be rearmed, plus rescheduling of a still-active periodic
timer. However, a 60-second unauthenticated probe in a new graphics-matched
prefix still fast-failed with `0xc0000409` at `0x14cd15c3d`, now without the
missing timer-export error. The shipping process exited with code 9 and no
visible window survived. **The unauthenticated probe still fails; acceptance of
the patched authorized launch remains unproven.**

A separate stock Wine 11.18 Staging probe, with a new prefix and the same
graphics payload, also reproduced the missing timer export and the same
fast-fail. A filtered SEH trace of patched 11.15 then showed a custom
`0xe056474e` noncontinuable exception entering the client's vectored handler at
`0x14cab8290`, followed by the fast-fail before that handler returned. A probe
for further Wine stub exceptions found none before the fast-fail. This localizes
the failure but does not identify the handler's failing condition or justify
changing its checks. Wine 11.19 Staging was built successfully in a persistent
local source/output tree (`teamfight-tactics-nix/build-startup-1119`); configure,
compilation, and installation happen locally, with Nix supplying only the
dependency/toolchain environment. Both timer regression architectures passed,
but a new graphics-matched unauthenticated prefix reproduced the same handler
and fast-fail. Release build definitions remain pinned to 11.15 pending
validation.

An independent offline software-exception probe passed on patched 11.15 in both
PE architectures: `RaiseException` and `RtlRaiseException` delivered the original
parameters to a registered vectored handler and resumed normally. The x64
context was 16-byte aligned and had flags `0x0010000f`; the x86 flags were
`0x0001003f`. This checks the basic continuable software-exception contract, not
the client's noncontinuable handler or its failing condition.

Local diagnostic-only instrumentation on 11.19 observed an aligned x64 handler
context with flags `0x0010000f`, and localized a loader failure on the same
thread inside that handler: `LdrLoadDll("dbgcore.dll")` returned
`STATUS_DLL_NOT_FOUND` (`0xc0000135`). The supplied module string's explicit and
terminated lengths both matched (22 bytes), rather than demonstrating a Unicode
string length bug. Wine's source lacked this DLL. A local candidate adds its two
documented minidump exports, forwarded to Wine's existing `dbghelp`
implementations; it does not fabricate dump success or alter the client's checks.
Offline x64/x86 tests passed for named/ordinal resolution, real self-process dump
writing, and reading the resulting system-information stream. Those synthetic
test files used delete-on-close and were absent after the tests.

With that candidate and another fresh graphics-matched prefix, the loader failure
disappeared and the unauthenticated client displayed a critical-error dialog
asking whether to create a crash dump. This improves error reporting, but is not
frontend acceptance or proof that the initial error is fixed. A test-only helper
was verified to click Yes on that exact owned dialog; it must share the client's
single `steam-run` sandbox because separate invocations have private Wine server
socket directories. Automatic acceptance is restricted to unauthenticated
scratch probes and is not enabled in the product or authenticated launch probes.
No client dump contents are read or included in diagnostics. A patched authorized
launcher comparison remains pending; no authentication profile is copied into
the scratch data root. Its first direct invocation stopped at Live region
authentication before starting Wine; that is not a client-crash result. The
retry runs through the project's `dev` wrapper to provide the embedded browser's
GIO/GTK dependency environment.

The fresh interactive sign-in then completed, but `launch` correctly refused
the installation as not current before starting Wine: the probe-created dump
files were outside the client-data exclusions and therefore counted as unexpected
managed-tree content. Inventory metadata identified exactly four regular,
zero-byte `.dmp` artifacts with the probe timestamps. Only those unchanged empty
artifacts were moved to the scratch root, without opening their contents;
non-empty dumps and trusted installation files were not moved or modified. This
preserves the updater's fail-closed verification rather than ignoring unexpected
files. The authorized launch comparison is being retried against the unchanged
client release.

That retry reported `Current` with zero missing, damaged, or obsolete files,
completed launcher authorization and shipping handoff, and retained one shipping
process and one visible window for the 300-second probe. Cleanup left no owned
prefix processes. The window contents were not observed, so this is **not yet
frontend acceptance**: an error dialog can also keep shipping alive. Also, the
native launcher sets its own error-only Wine debug channels, so the harness's
requested SEH trace does not propagate through that launch boundary. A focused
repeat uses local, metadata-only noncontinuable-exception diagnostics and raises
the owned client window for visual confirmation; no product handoff policy is
changed.

The focused 180-second authorized repeat reproduced the critical-error window,
not a frontend. Local Wine diagnostics recorded a noncontinuable exception
`0xe056474e`, flags `1`, with context flags `0x0010000f`. Installation health
was `Current` with zero missing, damaged, or obsolete files before launch. The
owned shipping window matched the known critical-error title. Cleanup left zero
owned prefix processes and moved one new zero-byte dump placeholder without
opening its contents. This establishes that the local Wine 11.19 candidate,
including the timer and `dbgcore` fixes, **does not fix the authorized startup
failure**.

After the user requested TFT logs, the expected prefix path
`AppData/Local/TFT/Saved/Logs`, other local application log directories, the
managed `TFT/Saved/Logs` and `Engine/Saved/Logs` trees, and the scratch root's
client log paths were checked. No log files were present. Authentication profiles
and account records were not inspected. The absent logs are consistent with an
early startup failure, but do not identify its cause. Further local diagnostics
target failed builtin exports, module loads, and thread-query statuses without
changing their results or the client's checks.

Investigation output
was reduced in memory to exception metadata and the missing DLL/export name;
client data, authorization arguments, and authenticated traffic were not
inspected or retained. Completed bounded probe processes were stopped. Riot binaries,
protection checks, TLS verification, and the four-key proxy policy are unchanged.

### FlsGetValue2 follow-up (2026-10-10, offline)

The next continuation inspected both repositories' current changes before editing.
It built the pending local Wine 11.19 query diagnostics incrementally. The first
attempt found missing `seh` debug-channel declarations in `ntdll/unix/process.c`,
`system.c`, and `virtual.c`; adding those declarations made build/install pass.
No process was using the experimental runtime before either build attempt. No
release runtime, Windows version, graphics setting, or client policy changed.

`FlsGetValue2` is absent from local Wine 11.19 and the checked upstream Wine
`kernelbase`/`kernel32` export tables. Microsoft's SDK metadata declares the API,
but the expected standalone documentation page was absent. Do not implement it
as a direct alias to `FlsGetValue`: the newer CRT path relies on preserving last
error, whereas Wine's original function deliberately changes it.

Read-only static inspection of the installed `RiotGamesApi.dll`, `rpatch.dll`,
and `discord_partner_sdk.dll` found explicit optional lookup handling. Their
CRT-style initialization records whether `FlsGetValue2` resolved, then continues
FLS allocation independently. When it is unavailable, their getter calls
`GetLastError`, the original `FlsGetValue`, and `SetLastError` to restore the saved
error. The PE import tables confirm those API names. No binary was changed.
These fallback paths make the earlier `c000007a` lookups poor evidence for the
startup cause. They do not identify the exact two runtime callers or rule out a
separate FLS implementation defect. No `FlsGetValue2` patch was added merely to
silence the warning.

An offline synthetic FLS test passed in both x64 and x86 on that build, with
`FlsGetValue2` absent from both export tables. It checked the original API's
last-error behavior and the caller-style fallback's preservation of last error,
null/non-null values, thread isolation, fiber isolation, and invalid-index
handling. This validates the tested fallback contract, not the client's full
startup path. The existing timer regression also passed on both architectures.
The offline prefixes were fresh and separate from the authenticated prefix.

Independent gpt-6.1-sol review confirmed the three DLLs' hashes and fallback
branches. It also identified a test limit: fresh-thread/fiber null reads go
through a wrapper that restores last error, so they do not distinguish an unset
slot from a raw `FlsGetValue` error. Native Windows comparison would be needed
to establish a defect there. No `FlsGetValue2` implementation was tested because
the export remains absent. The review still recommends deprioritizing that
missing export as the startup remedy.

A gpt-6.1-sol diagnostic review found that extensionless DLL requests could
appear as `module=other` even when Wine appended `.dll` for loading. A local-only
metadata correction now appends the same suffix to the sanitized, bounded
basename and normalizes known labels. Incremental build/install and synthetic
x64/x86 loader tests passed: extensionless, explicit-extension, and path-prefixed
missing names report the same basename/status; an unsafe label remains `other`.
Loader behavior and return values are unchanged. The 96-character cap and safe
character rules were not changed. The probe parser now preserves the existing
Wine hexadecimal thread/process prefix beside its five fixed metadata categories.
An offline AST-isolated parser test passed for valid/missing prefixes, event
order, and discarding unrelated payload; the probe itself was not launched.

Detailed source links, static RVAs, and binary identities are recorded in
`/tmp/opencode/flsgetvalue2-research.md`. This continuation has not launched TFT;
the authenticated frontend failure remains unresolved. The newly built query
metadata is available for the next explicitly authorized bounded comparison.

### Authorized diagnostic comparison (2026-10-10)

After explicit user authorization, an authenticated run with a 120-second cap
used
the same local Wine 11.19 runtime, dedicated prefix, client release, graphics and
player policy. Health remained `Current` with zero missing/damaged/obsolete files.
It reproduced the critical-error title, not a frontend. Two `FlsGetValue2` misses
and `e056474e` occurred on Wine thread `0168`. The firmware-table buffer-too-small
query, process-image-name size queries, optional service/COM exports and the
unclassified module load failure were on other threads. This does not establish
any of those earlier failures as causal. Wine source and existing tests confirm
the observed query statuses can be ordinary buffer sizing.

The run ended after about 62 seconds. The filtered output later recorded
`c0000409` at `0x14ccf91e3`; the shipping and prefix process counts were already
zero before cleanup. Unlike the previous
interruption-time observation, this record preceded the harness cleanup phase,
but whether the dialog was interacted with was not observed. Do not promote it
to a proven spontaneous initial crash condition. Cleanup remained at zero and
quarantined one new empty dump placeholder without opening it. No authenticated
dump acceptance, private data, raw logs, or client/check changes were used.
Fixed-only metadata is in `/tmp/opencode/startup-live-fixed-metadata-20261010.txt`.

A second authorized comparison followed a further local-only correction covering
`LdrLoadDll` early search-path failures and the final status after DLL
initialization. The incremental build passed. Synthetic x64/x86 fixtures verified
missing DLL (`c0000135`), rejecting `DllMain` (`c0000142`), invalid relative-path
search flag (`c000000d`), successful load/unload, and exactly one diagnostic per
failure. The live run again reported Current health, the two optional FLS lookups
and `e056474e` on thread `0168`, then the known critical-error title. No new loader
failure on that thread was exposed. This diagnostic line did not identify a Wine
behavior defect and will not be broadened into relay/argument tracing.
Fixed-only output: `/tmp/opencode/startup-live-loader-coverage-fixed-20261010.txt`.
The test lasted about 122 seconds including cleanup. One shipping process and one
visible error window remained before cleanup; no `c0000409` was captured in this
run. Cleanup left zero prefix processes and moved one new empty dump placeholder
without opening it. Process survival was again an error-dialog false positive.

The final basic exception regression also passed on x64/x86: synthetic
noncontinuable `RaiseException` and `RtlRaiseException` preserved code, flags,
arguments and aligned full context through VEH, then ordinary application SEH
consumed each exception once. VEH returned `CONTINUE_SEARCH`; no attempt was
made to resume a noncontinuable exception. x64 used native Clang SEH; x86 used
Wine's application SEH helper and existing `winecrt0` after the installed Clang
x86 target failed to generate its tables. That compiler failure occurred before
Wine ran and is not a Wine regression. This passes basic dispatch contracts, not
the original TFT failure condition. No behavior patch resulted.

### Current PBE control preparation and authorization limit (2026-10-10)

A separate trusted PBE installation was created under
`/mnt/data1/spatula-bench-scratch/current-pbe-wine1119-20261010-d3a1ef41`, with its
own fresh Wine 11.19 prefix. Trusted `ensure` and separate `verify` both reported
Current with zero missing/damaged/obsolete files. Release:
`rls-18.5.0.5675632.Set18FullPC.Shipping.pbe`, id `DC92554D1CE20D55`, selected
uncompressed content about 7.51 GiB. Its ten graphics DLLs were byte-verified
against the Live baseline. No prefix or sign-in data was copied.

The first bounded PBE attempt reached the same custom exception and critical-error
title. The user then said "oops it was pbe, ask again pls" and requested a new
sign-in. This does not establish which account was used or its eligibility. The
observed PBE failure remains evidence; the intended eligible-account comparison
is unconfirmed, not disproved by a verified account mismatch.
The owned harness was interrupted; finally cleanup left zero prefix processes
and quarantined one new empty dump placeholder without reading it. At the user's
retry request, the normal `clear-sign-in-data --channel pbe` operation cleared
only this temporary PBE root. Live sign-in data was untouched.

The fresh four-minute retry never passed `Waiting for browser authorization`.
It started no Wine/shipping process and produced no client exception. It ended at
the time limit with zero prefix processes after cleanup. This is an incomplete
interactive authorization, **not a PBE Wine crash result**. Fixed-only output:
`/tmp/opencode/startup-pbe-fixed-metadata-20261010.txt`. The intended PBE control
still needs the user to complete normal login with an eligible account.

### Live BR1 startup investigation (2026-10-09)

Observed on the managed Live BR1 installation, not the validated PBE recipe:

- CLI reconcile and verification reported current content with no missing,
  damaged, or obsolete files. Runtime preparation and authorization completed.
- One retry failed with `BootstrapExited`; another detected the owned shipping
  process and handed off, followed by a Wine exception error. No visible frontend
  or TFT/crash log was produced in the managed install or prefix.
- Filtered Wine module/exception stderr reported unhandled exception `0xc0000409`
  at `0x14cd15c3d`. Read-only inspection of the managed shipping executable found
  an explicit `int 0x29` fast-fail instruction at that address in `.riot1`.
- Vulkan enumeration inside the same `steam-run` environment successfully found
  the Radeon RX 6750 XT with the development shell's pinned Mesa 26.2.2.

This is evidence of an early explicit fast-fail, not proof of its underlying
condition or of a specific anti-cheat decision. Live compatibility remains
unconfirmed. No binaries or protection checks were modified. Process handoff
remains distinct from a rendered frontend.

### Validated PBE frontend

An interactive browser authorization followed by a direct `TFTClient.exe`
launch reached a visibly rendered TFT frontend under Wine on KDE Wayland.

The successful run used all of the following together:

- Wine 11.4 Staging from `/mnt/data1/spatula/wine`.
- A clean prefix at `/mnt/data1/spatula-tft-pbe-prefix`.
- DXVK 2.7.1 from the same Wine bundle.
- VKD3D-Proton 3.0.1 from the same Wine bundle.
- The standalone PBE client installed under the existing `/mnt/data3` PBE
  tree.
- A fresh Riot browser authorization code and PKCE verifier passed through the
  reproduced `rso_auth.authorization-key` contract.

This configuration is therefore sufficient for the authorized frontend to
render. The experiment did not isolate Wine, DXVK, or VKD3D independently, so
it does not yet prove that every component or override is necessary.

## Evidence

The following results were observed live:

- Starting TFT without an authorization key opened a window with the TFT icon,
  but the window remained black.
- Repeating that unauthenticated test with a clean prefix and matching
  DXVK/VKD3D produced the same black window.
- Starting TFT with a fresh authorization key rendered the frontend.
- Relaunching immediately with the same prefix and RiotGamesApi persistence
  path, but without an authorization key, returned to a black window.
- Riot rejected `http://localhost:8765/redirect` for
  `teamfighttactics-client`.
- The reproduced `http://localhost/redirect` callback on port 80 completed.

The black window is therefore not sufficient evidence of a graphics failure.
In these runs it distinguished the missing authorization-key launch from the
authorized launch. Client-owned persistence did not resume the frontend during
the one immediate relaunch tested here. That does not prove that RiotGamesApi
never persists credentials; it proves only that its stored state was not a
substitute for `rso_auth.authorization-key` under these conditions.

## Prefix Construction

Historical Spatula source initializes a prefix with:

```text
steam-run env \
  WINEPREFIX=/mnt/data1/spatula-tft-pbe-prefix \
  WINEDEBUG=-all \
  WINEDLLOVERRIDES=mscoree,mshtml= \
  /mnt/data1/spatula/wine/bin/wine wineboot -u
```

The old `PHASES.md` also describes an `install_dxvk()` step, but that function
is absent from the checked-in Lisette source. The available Wine bundle was
used as the authoritative graphics payload instead of copying an existing
prefix.

The clean prefix received:

| Prefix destination | Payload |
|---|---|
| `drive_c/windows/system32` | x64 DXVK `d3d9`, `d3d10core`, `d3d11`, and `dxgi` |
| `drive_c/windows/system32` | x64 VKD3D-Proton `d3d12` and `d3d12core` |
| `drive_c/windows/syswow64` | x32 DXVK `d3d9`, `d3d10core`, `d3d11`, and `dxgi` |

The bundle's x32 VKD3D-Proton directory is empty, so no x32 `d3d12` or
`d3d12core` payload was installed. Source and destination DLLs were compared
byte-for-byte after installation. The initialized prefix reported Windows
10.0.19045 through `cmd /c ver`.

Do not open this prefix with another Wine build. Wine may migrate or overwrite
prefix files before running the requested command.

## Launch Environment

The rendered run used:

```text
WINEPREFIX=/mnt/data1/spatula-tft-pbe-prefix
WINEDEBUG=-all
WINEESYNC=1
DXVK_STATE_CACHE_PATH=/mnt/data1/spatula-tft-pbe-prefix/dxvk-cache
WINEDLLOVERRIDES=mscoree,mshtml=;d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n
```

The dedicated DXVK cache directory remained empty after the experiment. This
fact alone does not prove whether DXVK was loaded because current DXVK behavior
and the exercised rendering path were not instrumented.

The game files were executed directly from:

```text
/mnt/data3/Lutris Games/league-of-legends-pbe/drive_c/Riot Games/Teamfight Tactics/PBE/TFTClient.exe
```

The old `league-no-vgk` wrapper and its broad public Client Config rewrite were
not used and must not be reintroduced. A later, narrowly scoped player-policy
proxy is documented below.

## OAuth Callback On Linux

The Riot client registration used by TFT requires the exact
`http://localhost/redirect` URI in the tested flow. Because this Linux host
normally reserves ports below 1024, the test temporarily changed
`net.ipv4.ip_unprivileged_port_start` from `1024` to `80` through `pkexec`.
The value was restored to `1024` immediately after the callback completed.

This was a test-only workaround. It has been superseded by the product's
embedded navigation interception: the exact callback URL is validated and
cancelled inside the dedicated webview before a loopback request is made. The
product does not bind port 80 or change the system-wide sysctl. See
`docs/webview-auth-findings.md`.

## Wayland Screenshot Validation

`xdotool` did not reliably detect the Wine window under KDE Wayland. KDE's
`spectacle --activewindow` successfully captured the focused window to a
temporary file. The image was analyzed locally without displaying its pixels:

```text
dimensions=1920x1036
mean_luminance=0.5537
luminance_stddev=0.0235
near_black_percent=0.00
```

The temporary image was deleted immediately. The user independently confirmed
that the TFT frontend rendered. Future captures of authenticated UI must remain
window-scoped and temporary, and must be redacted before visual inspection if
they can contain account identifiers.

## Security Boundaries

- The probe did not intentionally write the authorization code, PKCE verifier,
  or encoded authorization key. The encoded key was necessarily exposed in the
  child process arguments, and the browser handled the callback URL.
- The test did not read or retain TFT logs, private settings, lockfiles,
  authenticated traffic, account data, or persistence contents.
- Process arguments were not printed because the settings contain the one-use
  authorization key.
- Test processes were stopped after each bounded run.
- The temporary port policy change was restored.

## Next Questions

- Confirm the authorized launch repeatedly before promoting it from `observed`
  to `reproduced` evidence.
- Determine whether all native graphics overrides are required through bounded
  one-variable-at-a-time tests using fresh authorization each time.
- Keep the embedded callback interception fail-closed; callback-port planning is
  superseded and must not be revived without new evidence.
- Keep browser-session reuse as the only currently demonstrated login
  convenience. Do not design around RiotGamesApi persistence until a launch
  without a fresh authorization key is reproduced.

## Managed Runtime Launch (2026-08-02)

This section records the automated managed-runtime launch, which implements the
manual recipe above from launcher-owned state. Status: `observed`, not yet
promoted to `reproduced` (repeatability across several consecutive runs is not
confirmed). The run exercised the launcher's own runtime acquisition, prefix
provisioning, and supervised launch instead of the manually assembled prefix.

### Result

A live `run` reached `phase Client ready` and handed off to a running TFT
client:

- The supervision loop observed the shipping process, treated the bootstrap's
  exit as a normal handoff, and reported `phase Client ready`.
- `drive_c/users/eki/AppData/Local/TFT/Saved/Logs/TFT.log` contained each
  readiness signal exactly once: `"loginState":"Authorized"` and
  `Entering state [ETFTFrontendState::Home]`.
- Wine stderr captured via `SPATULA_WINE_STDERR` showed `vkd3d-proton`
  pipeline-cache activity, confirming DXVK/VKD3D loaded and the client
  rendered.

### How the managed flow implements the recipe

- **Runtime acquisition** (`src/runtime.rs`) resolves the approved
  `teamfight-tactics-nix` GitHub latest release into exactly one `.tar.gz`
  artifact and one `.sha256` checksum, downloads through a bounded HTTP source,
  verifies the expected size and SHA-256 digest, extracts safely into a staging
  sibling (rejecting traversal, external links, special files, duplicates, and
  oversized entries), validates `bin/wine` and `bin/wineserver`, and records
  strict `.runtime-state.json` only after promotion.
- **Prefix provisioning** (`RuntimeManager::ensure_prefix`) now installs the
  runtime's graphics payload into the prefix exactly as the manual recipe did:
  `share/dxvk/x64/{d3d9,d3d10core,d3d11,dxgi}.dll` and
  `share/vkd3d-proton/x64/{d3d12,d3d12core}.dll` into `system32`, plus
  `share/dxvk/x32/{d3d9,d3d10core,d3d11,dxgi}.dll` into `syswow64`.
  Installation is byte-verified by comparing the complete source and destination
  contents (with length checked first) and self-healing: missing or mismatched
  DLLs are recopied, which is what replaced the Wine builtin DLLs that had
  survived an earlier partial pass.
- **Wine process construction** (`src/platform/linux.rs`) runs Wine under
  `steam-run` with `WINEESYNC=1`, `DXVK_STATE_CACHE_PATH`/`VKD3D_SHADER_CACHE_PATH`
  under the prefix, and native overrides for `d3d9`, `d3d10core`, `d3d11`,
  `dxgi`, `d3d12`, `d3d12core` in addition to the `mscoree`/`mshtml`
  suppression.

### Key behaviors observed and fixed

- **`steam-run` must be detected through symlinks.** `program_on_path` uses
  `Path::is_file()`, which follows symlinks. On NixOS `steam-run` is a symlink
  into the Nix store; a `symlink_metadata`-based check misses it and Wine then
  runs through the `stub-ld` loader, which aborts with "NixOS cannot run
  dynamically linked executables intended for generic linux environments".
- **Bootstrap handoff.** `TFTClient.exe` is a hand-off stub: it spawns
  `TFTClient-Win64-Shipping.exe` and exits while the shipping client keeps
  running and hosts the CEF frontend. Supervision checks the operation-owned
  shipping process first and hands off responsibility immediately when it is
  running. A bootstrap that exits without producing a shipping client gets a
  30 s grace period (`BOOTSTRAP_HANDOFF_GRACE`) before failing. Handoff is not
  evidence of authorization, frontend readiness, or game readiness.
- **`terminate_tree`** signals the bootstrap's process group with SIGTERM, then
  every process whose `/proc/*/environ` carries `WINEPREFIX=<managed prefix>`,
  drains up to 5 s, then SIGKILLs survivors and hands the child to a reaper
  thread. `wineserver -k` is deliberately not used: Wine hardcodes its server
  socket under `/tmp/.wine-<uid>/server-<dev>-<ino>`, and steam-run's
  `--tmpfs /tmp` makes that socket invisible to later invocations, so a
  cross-sandbox `wineserver -k` always fails.
- **NTFS data roots are unsupported for prefixes.** Wine cannot create the
  colon-containing `dosdevices/c:` entry on NTFS; the working root is on a
  native Linux filesystem.
- **`SPATULA_WINE_STDERR`** is a development-only diagnostic: when set, Wine
  stderr is written to that file; otherwise it goes to `Stdio::null()` (the
  validated recipe). Wine's `err:module`/`err:winediag`/`vkd3d-proton` lines
  were essential for diagnosing the payload issue. This historical bounded
  investigation does not authorize broad log inspection: production supervision
  does not read Riot or Wine logs, and agents/tests must not inspect or retain
  them.

### Security boundaries

As with the earlier experiment, the managed run never logged Wine command
arguments (they can contain the one-use authorization material), did not
inspect or retain authenticated client data, and terminated only the process
tree it started. After handoff the launcher leaves the running TFT client under
user control.

## Linux keypair attestation compatibility

RiotGamesApi exposes a built-in `ActiveBypass` state for platforms where its
keypair attestation support check is unavailable. Spatula selects that state
only for Linux/Wine launches by adding this top-level object to the existing
encoded `-riotgamesapi-settings` document:

```json
{
  "keypair": {
    "enabled": true,
    "rollout_percentage": 100,
    "attestation": {"bypass": true}
  }
}
```

The setting is an internal platform policy, not a preference or environment
switch. Native Windows launches omit `keypair` and retain the client's default
attestation behavior. This path does not rewrite public Client Config responses
and does not implement or emulate TPM hardware, Vanguard, NCrypt persistence,
or a successful server-verified attestation. The encoded settings remain
secret because the same document carries the one-use authorization key; logs
and debug formatting must never expose it.

Unit coverage verifies the exact nested object, complete omission under the
default policy, host-platform selection, and existing secret redaction. A
bounded real-display PBE launch with Wine 11.15 on 2026-08-24 confirmed
`Attestation bypass configured`, `attestationState=ActiveBypass`,
`keypairSupported=true`, Authorized, Home, and the launcher's `Client ready`
signal. This proves selection and acceptance of the client's bypass state in
that run; it is not evidence of hardware-backed attestation.

## Linux player-policy compatibility

The keypair `ActiveBypass` is necessary but does not control TFT's later
Vanguard policy/UI path. Matched current-build investigation runs showed that
the old public-response changes, including installer dependency removal and
public Vanguard booleans, still produced `VAN-83`. Spatula therefore does not
carry those changes.

For Linux/Wine only, Spatula starts a dedicated loopback Client Config proxy
subprocess pinned to `https://clientconfig.rpg.riotgames.com`, places its URL in
the secret-bearing RiotGamesApi settings document, and resets launcher-owned
RiotGamesApi persistence before launch. The subprocess survives launcher
handoff, monitors only whether the managed Wine prefix still has processes, and
exits after the client closes. It holds a private cross-process launch lease for
that lifetime so two launchers cannot concurrently reset shared RiotGamesApi
persistence or start the same managed prefix. Public responses pass through
unchanged. Only a TFT player response matching the launcher's selected PBE or
Live channel may be changed, and only these Boolean keys are set to `false`:

```text
tft.client_settings.vanguard.required
tft.client_settings.vanguard.netrequired
lol.client_settings.vanguard.enabled
lol.client_settings.vanguard.enabled_embedded
```

The proxy forwards end-to-end request headers because authenticated player
requests require them, but it never logs headers, response bodies, query
values, or unrelated player configuration; the subprocess deliberately starts
before the normal logger is initialized. It binds only to `127.0.0.1`, uses the
fixed Riot HTTPS upstream without redirects, bounds response bodies, strips
conditional validators from transformed traffic, and fails closed when a
target response is unsuccessful, malformed, or contains an allowlisted key with
a non-Boolean type. Native Windows continues to use Riot's origin directly and
retains the client's default policy.

The investigation's build-5358213 run reached Authorized and Home without the
`VAN-83` modal and subsequently completed a working Normal match while this
four-key player profile and `ActiveBypass` were in force. This is compatibility
evidence for the current standalone TFT PBE client under Wine; it does not run
Vanguard, fabricate attestation, or weaken TLS verification.

A bounded region-confirmed Live BR1 run on 2026-08-28 first reproduced the
post-authorization startup stall while Live player responses passed through
unchanged. Selecting `live` as the proxy's exact patchline matcher then reached
the shipping process, Authorized, a visibly rendered frontend, and the Home
transition before launcher handoff. This is one observed Live-region run, not
evidence for every Live region or future client build.

On 2026-08-31, a later Live BR1 build reached the shipping process, Authorized,
and a visibly rendered lobby but emitted `Entering state
[ETFTFrontendState::Lobby` instead of a Home transition. The old Home-only gate
therefore timed out and terminated a successfully started client. The gate was
then extended to accept Lobby alongside Home.

The same Live BR1 client later exposed a distinct active-game startup path. A
relaunch while a Normal match was still active emitted fresh Authorized and
`Reconnecting to GameId[` but no frontend-state transition, then entered the
board successfully. Supervision was extended to accept that exact value-redacted
prefix as the third readiness signal. A subsequent live reconnect returned
`Client ready` and handed off normally.

### Unconditional shipping-process handoff (2026-09-20)

Startup supervision now transfers responsibility as soon as the owned shipping
process is detected, without reading or waiting for those log signals. The
configuration proxy and its prefix lease remain alive through handoff so the
client can finish loading, authorize or reconnect. The status is `Client running`;
it does not assert that a match or frontend is ready. Linux detection requires
the exact shipping executable as argv[0] in the managed prefix; Windows detection
uses membership in the operation's job. Offline regressions cover missing logs,
active-match reconnect without frontend evidence, and timeout/cancellation races.
Live validation of this revised policy is pending.

## Live lobby CPU observation (2026-08-31)

A bounded profile of that Live BR1 lobby found that the client's selected
120 FPS limit, rather than one isolated runaway thread, drove most of its CPU
use. Over a 20-second `/proc` sample, the main game thread used 46.5% of one
core, two foreground workers used 23.8% and 22.0%, eight background workers
used 7.9-9.5% each, the render thread used 14.6%, and the RHI thread used
12.0%. The task workers woke roughly 2,700-8,800 times per second.

`perf` samples showed both real RADV command recording on the foreground and
background workers and Unreal's adaptive worker wait loop. The wait loop
accounted for 22-36% of each worker's samples: short gaps between recurring
render tasks caused workers to spin before parking, but the spin was not the
producer of the tasks. Minimizing the window reduced total client CPU only from
240.7% to 206.0%, and restoring the still-unfocused window returned it to
236.4%, so visibility did not make the lobby meaningfully idle.

Changing only TFT's supported in-game frame-rate limit from 120 to 60 in the
same lobby approximately halved the complete task/render pipeline. The main
thread fell to 23.0%, foreground workers to 13.1% and 12.2%, background workers
to 4.4-5.1% each, the render thread to 8.0%, and the RHI thread to 6.1%; worker
wake rates also approximately halved. Total client CPU was roughly 130-140%,
while 80 quarter-second GPU samples averaged 17.6% busy (8-29% range). A second
profile retained the same workload shape and found no separate lobby-only hot
spot hidden by the original cadence.

This is an `observed` single-machine A/B, not evidence that the launcher should
override a user's game-wide frame-rate preference. It does show that the high
120 FPS lobby load scales with TFT's own frame cadence and that the game's
supported 60 FPS setting is an effective mitigation on this host.

## Live normal-match CPU observation (2026-08-31)

A later bounded profile followed the same Live BR1 process into a normal match.
At the selected 60 FPS limit, a 20-second `/proc` sample measured 485.4% raw
process CPU. The primary game thread used 79.4% of one core, two foreground
workers used 48.9% and 47.0%, each of eight background workers used 22.5-24.7%,
the render and RHI threads used 23.6% and 20.4%, and the busiest VKD3D queue and
RHI submission threads used 14.5% and 11.2%. Worker wake rates reached roughly
4,200-9,200 voluntary switches per second. GPU busy averaged 29.5% over 80
quarter-second samples (19-41% range), so the GPU was not saturated.

Changing the supported in-game limit to 120 FPS and allowing it to settle did
not change this match workload: the corresponding sample measured 489.0% raw
CPU with effectively identical per-thread load, wake rates, GPU range, and
instruction count. Unlike the lobby A/B, the menu limit was therefore not the
governing constraint at that point in the match. The evidence does not
distinguish a CPU/task-dependency limit from another effective presentation
cadence.

Function-level sampling and PE unwind boundaries identified several parts of
the workload despite the stripped shipping executable:

- Unreal's worker spin-before-park function accounted for 17.3% of task-worker
  cycles, or about 9.6% of all non-layer client cycles. It consumed roughly 0.47
  core at the observed load but did not create the recurring tasks.
- Packed skeletal-pose extraction accounted for 12.0% of worker cycles and
  6.7% of all non-layer cycles. Its quantized track reads, SIMD shuffles,
  interpolation, and transform writes match the shipped ACL plugin and Unreal's
  ACL decompression path. Nearby animation sampling, curve/track lookup, and
  skeletal output helpers added more dispersed work.
- The Renderer/RenderCore PE region accounted for 10.6% of worker cycles, 29.4%
  of render/RHI cycles, and 9.4% overall. An embedded
  `RenderCore/Private/RenderingThread.cpp` reference independently anchors this
  address region. RADV and `d3d12core` leaf functions added 5.4% and 2.3%
  overall, including command recording performed from task workers.
- Per-thread hardware counters measured only 0.41-0.48 instructions per cycle
  on task workers, 0.28 on the primary game thread, and 0.36 on the render
  thread. Generic cache-miss ratios were approximately 28% on workers and
  42-44% on the game/render threads, while L1 data-load miss ratios were only
  6.2-7.7%. Frontend-stalled cycles measured 18-24% on workers, 31% on the game
  thread, 45% on the render thread, and 38% on RHI. The pipeline is consequently
  dominated by worker waits and a broad, branchy engine code footprint with
  deeper-cache actor, bone, curve, and render-state traversal, not just
  arithmetic inside the pose decoder.

Short phase-labelled samples measured 366.1% raw CPU in a carousel/transition,
381.0% in one combat interval, and 417.6% in one planning interval. Planning and
combat retained nearly the same function mix, and combat introduced no dominant
simulation-only function. The match baseline therefore tracks visible actor,
idle-animation, effect, UI, and render-state population more strongly than the
combat/planning distinction in these samples.

The Vulkan low-latency layer's timestamp-reaper thread was identified
separately and excluded from all function percentages above. It used about 25%
of one core in a later interval; in that interval the complete process measured
509.7% while the game-side total after excluding the three layer-owned threads
was 484.8%. A 12-second minimize control was inconclusive because XWayland kept
the game rendering: GPU busy remained 27.1% and the function mix did not change
materially. These are `observed` samples from one match and one machine, not a
claim about every board composition, round, client build, or platform.

## Unreal animation-control experiments (2026-08-31)

Debug-only, non-persisted launch profiles tested the compiled Unreal controls
through narrowly allowlisted `ExecCmds` arguments. `a.URO.ForceAnimRate 2`
reduced a 120 FPS lobby from approximately 241% to 139% raw CPU: background
workers fell from 7.9-9.5% each to 2.4-3.1%, foreground workers approximately
halved, and GPU busy averaged 13.4%. This demonstrates that some lobby skeletal
components opt into Update Rate Optimizations.

The same control did not reduce Normal-match work. A two-frame profile measured
410.7% game-side CPU in one planning interval, while packed pose extraction
remained 17.1% of worker samples. Raising the forced animation interval to ten
frames still left approximately 470% game-side CPU on a later board and packed
pose extraction at 15.5% of worker samples. The absence of a large CPU or pose
extraction response at ten frames is strong evidence that the sampled board
units do not enable URO.

Two other isolated profiles were also negative. `r.SkeletalMeshLODBias 1` left
packed pose extraction at 15.1% of worker samples and did not lower total work;
either the relevant units have no materially smaller authored bone LOD or the
bias affects only other mesh work. Enabling the Animation Budget Allocator with
a 1 ms budget left packed pose extraction at 16.1% of worker samples, indicating
that the sampled match components are not registered as budgeted skeletal mesh
components. Absolute process totals varied with board population and transient
shader precompilation, so the component-level conclusions rely on the unchanged
worker/function mix rather than cross-round totals.

These are `observed` results from one Live BR1 match and client build. They rule
out global launch-time URO, skeletal-LOD bias, and Animation Budget controls as
reliable match mitigations for this build. Enabling URO on board components,
using budgeted skeletal mesh components, visibility-based ticking, significance
policies, or adding authored bone LODs requires TFT's Unreal project and cannot
be safely retrofitted by the launcher.

### Patchless Live exception history — 2026-10-11

The first authenticated Live GDB observation completed in 123.28s without supervisor timeout. Normal Current0/auth/handoff reproduced the same critical-error window, not a usable frontend. Target-thread ring count1/dropped0: only e056474e flags1 at kernelbase RVA50de3. There were no earlier captured PE-dispatch events on that target thread after attach; this does not prove no earlier, other-thread, Unix-contained, or nonexception failure. Probe and parent initially reported one remaining scoped process; the outer supervisor's final validated-owned count reached zero. No runtime changes occurred. No causal Wine defect is identified.

Synthetic controls proved own hardware-trap consumption, genuine native INT3 forwarding and pending-trap detach, ordinary software handlers, scoped descendant cleanup, and bounded output filtering. GDB native siginfo lookup internally fetches full native siginfo but uses only signo; no payload/address, private content, or client dump was inspected. Public map identity retains exact path/inode/VMA-device checks, with a public read-only self-map to handle Btrfs stat-device differences. Image COW remains frozen and unbuilt.

### Process-wide Live exception history — 2026-10-11

The changed process-wide Live observation completed in123.28s: Current0, normal authorization/handoff, same critical-error window, no usable frontend. Target ring1/drop0 and process total1/count1/drop0/threads1/target_thread1 contain only e056474e flags1 at kernelbase RVA50de3. No earlier PE dispatch was observed in the attached process after attachment; this does NOT rule out pre-attach, Unix-contained, nonexception, or unobserved failure. No ordinary earlier public failure site or causal Wine defect was identified. Probe and parent each left1 scoped descendant; final supervisor cleanup reached0. Stop exception-history expansion and unchanged Live retries. Image COW remains frozen/unbuilt; ordinary COW+WPM installed, diagnostics rolled back, no runtime or permission change for these tests.

No further exception-history expansion or speculative Wine patch follows from this negative observation. Frontend acceptance remains unmet.


### Authorized native Windows reference and OEM-driver retest (2026-10-12/13)

The matching Live shipping executable (SHA256 `3beec201b8f0858814984c8ba30d6700e9fa2f820f845f64173d493fb9002de7`) was installed on Windows 10 x64. A separate Spatula installer defect was reproduced: Windows `File::open(...).sync_all()` needs a write-capable handle. The narrow Windows-only `sync_tree` fix preserves real flush/error handling; native updater tests passed 14/14, host tests 196/196 with 3 ignored, and normal installation completed Current/missing0/damaged0/obsolete0. This is not evidence of the Wine startup cause.

With explicit user approval, the exact-device-compatible Lenovo X250/HD5500 package `n10dt20w.exe` upgraded driver 20.19.15.4531 to 20.19.15.5126. Official hash/size and valid Lenovo/Intel Authenticode signatures were checked; the previous driver was exported for rollback. Normal OEM installation exited0, reboot was verified, and Windows reported the device healthy. No unsupported driver forcing or security change was used. The legacy driver family remains end-of-support.

After normal Windows desktop sign-in, the same-build authenticated Live launch completed Current health, `Client running`, and CLI exit0. A bounded pipe-drain observer fixed the earlier inability to observe CLI exit when descendants retained output handles. The same owned 535x295 known-graphics-driver-issues warning appeared; normal No declined its download link. No owned Win32 top-level window appeared afterward, including the final observation at shipping uptime1076s. Shipping remained alive (196MiB, CPU19.4s); no scoped ApplicationError was recorded. **No usable native frontend was demonstrated.** The long final uptime includes diagnostic preparation, not a new launcher timeout constant or proof of progress.

One read-only Wait Chain Traversal probe used flags0, at most64 owned root threads and16 nodes per chain, with a120s outer helper deadline. The first CLR Join synthetic fixture did not expose its dependency and was rejected; a corrected native thread-handle wait fixture passed without relaxing assertions. The single live probe successfully queried22 threads and returned only thread nodes (19Blocked/3Running), no reported cycle and no API failures. This does not identify the blocked dependency or prove absence of deadlock. No object names, stack/register payloads, dumps, authenticated logs, or private text were exposed. Independent source review found no concrete post-handoff launcher rendering defect.

Scoped cleanup reached zero owned TFT/Spatula processes; temporary launch/UI tasks were removed. The native comparison remains inconclusive, and **the Wine frontend goal is unmet**. No further driver changes, unchanged launches, diagnostic expansion, or speculative Wine/image-COW patch follows from this result. Image COW stays frozen/unbuilt. Evidence: `/tmp/opencode/tft-native-postdriver-result-20261013.json`, `tft-native-wct-live-20261013.json`, and `tft-native-postdriver-source-review.md`.
