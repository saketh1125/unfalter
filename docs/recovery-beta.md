# Recovery Beta Development (`recovery-lab`, Developer-Only)

The first action is `disable-startup-entry` for one registered Windows logon task owned by the requesting user. It changes only the task's enabled flag. Undo restores the observed prior flag.

In Unfalter `0.2.0`, recovery commands (`plan`, `apply`, `undo`, `recover`) remain **developer-only** behind `--features recovery-lab` and are **excluded from default release binaries**:

- PowerToys (`\PowerToys\Autorun for saket`) failed the task permissions/ACL policy check.
- Auto Dark Mode is not installed and remains unverified.
- No other real third-party startup task under the tested standard user qualified under the strict owner, DACL, least-privilege interactive token, and single current-user logon trigger policy.

All authorization, journal, and undo checks remain preserved intact in source and tests behind `recovery-lab`.

The optional Windows desktop lab build uses the same fixture admission, private journal, and native readback. Its Recovery Lab panel under **Startup & Background** offers one fixed target. Disable and Undo each require a foreground Windows confirmation. **Check pending recovery** records the observed state without attempting the mutation again. Standard desktop packages leave startup entries read-only. See the [desktop build instructions](../desktop/README.md).

## Threat model and admission

- Treat plans, journal rows, task definitions, task paths, and account display names as input. Re-resolve the task from the current Windows identity and the built-in policy. Match the exact canonical task path, owner, principal, single current-user logon trigger, least-privilege interactive token, definition, access policy, and reviewed executable identity. Refuse protected, shared, elevated, ambiguous, or changed targets.
- Development may use a disposable lab fixture under a non-elevated user. Ship support for a real app only after its identity, owner, dependencies, and expected behavior have been reviewed. Keep the lab fixture out of public release builds.
- Display the exact action, user scope, states, expiry, side effect, and undo behavior. Require foreground confirmation naming the operation. Bind it to the requester, current policy and exact live state. Expired, consumed, or changed plans require a fresh plan.
- Serialize recovery through a per-user lock and journal separate from diagnostic history. Commit and flush a prepare record before any native change. Query the current state again immediately before the native call and verify it afterward. The Windows enabled setter is a separate call from the read, so the adapter cannot promise a compare-and-swap against an administrator or another process running as the same user. Block on detected drift and preserve the journal for manual review.
- A journal is evidence of intent and observation. Crash reconciliation reads the exact live state and records what it finds without calling the native setter. Undo needs new consent and is allowed only while the target still matches the observed apply result. A readback receipt, functional evidence, and boot-performance evidence are distinct.

## Native evidence and release gate

A Windows 11 host spike used a standard user token and a disposable, initially disabled task. Its owner and current-user logon trigger resolved to the same SID. The DACL granted access only to the current user, SYSTEM, and Administrators. The task used the interactive token at least privilege. Toggling the flag removed or restored only `Settings/Enabled`, with an exact XML round trip. The task never fired and was removed.

The lab CLI also saved a plan for a separate native fixture, rejected piped confirmation with exit 6, and left the enabled flag and exact definition unchanged. A fresh `status` created no journal. After planning, status read the restricted journal successfully. SQLite tests cover durable prepare after reopen, consumed plans, pending-operation admission, readback, and atomic rollback when prepare runs out of space.

An opt-in native adapter test rejected an expired intent, disabled the disposable task, verified readback, and restored the original raw task XML and enabled flag. The host test fixture was removed. This test exercises the adapter directly. The interactive workflow still needs the isolated VM gate.

The automated workflow tests exercise a disposable target and the real SQLite journal. A child process exits immediately after durable prepare and immediately after the target change. After reopening the journal, recovery identifies unchanged, applied, and replaced targets without changing them. A separate test verifies fresh approval for undo and rejects post-approval drift before prepare. The optional native workflow test also checks journalled apply and undo against the disposable Windows task using test approval.

An isolated Windows VM must still verify an actual logon, functional behavior, exact consent and expiry, duplicate and concurrent requests, interruption at each journal boundary, storage failures, and verified undo before recovery commands can graduate out of `recovery-lab`. See Microsoft's [task enabled property](https://learn.microsoft.com/en-us/windows/win32/api/taskschd/nf-taskschd-iregisteredtask-put_enabled), [security descriptor API](https://learn.microsoft.com/en-us/windows/win32/api/taskschd/nf-taskschd-iregisteredtask-getsecuritydescriptor), and [task security contexts](https://learn.microsoft.com/en-us/windows/win32/taskschd/security-contexts-for-running-tasks).

## Run the lab in a Windows VM

Use a disposable, non-elevated local account. In Task Scheduler create one root task named `Unfalter-Recovery-Lab-<current-user-SID>` with description `Unfalter recovery lab fixture v1`. Set it to run only when that user is logged on, with highest privileges unchecked. Set one enabled logon trigger for that same named user and a single action for the absolute Windows System32 path to `whoami.exe`. Leave arguments and the working directory empty. Keep the task enabled for the initial plan.

```powershell
cargo build --locked --features recovery-lab --bin unfalter
$userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$task = "\Unfalter-Recovery-Lab-$userSid"
$exe = ".\target\debug\unfalter.exe"
& $exe plan disable-startup-entry $task --json
& $exe apply <plan-id>
& $exe undo <operation-id>
& $exe recover
& $exe status --json
```

Replace the angle-bracket placeholders with the IDs from the previous command. Both apply and undo require the exact confirmation shown in the terminal. The journal is stored in the Windows Local AppData known folder under `UnfalterRecoveryLab`, separate from diagnostic history. Remove the disposable task after testing. Recovery outputs carry local task identifiers and belong with the lab evidence.

With an enabled disposable fixture in place, the optional native adapter test can verify expiry and the exact flag round trip without waiting for logon.

```powershell
$env:UNFALTER_TEST_RECOVERY_TARGET = $task
cargo test --locked -p unfalter-cli --features recovery-lab --lib native_fixture_round_trips -- --ignored
cargo test --locked -p unfalter-cli --features recovery-lab --lib native_fixture_workflow -- --ignored
cargo test --locked -p unfalter-cli --features recovery-lab --lib native_fixture_desktop_declines_then_verifies_disable_and_fresh_undo -- --ignored
```
