# Suspend store, version 1

Companion to `suspend-protocol.md`.

Status: version 1, implemented by Kallichore with `--suspend-dir`.

## 1. Purpose and constraints

- Source of truth for which sessions are suspended, and where their data is.
- **Several supervisors use one store at the same time.** Positron Desktop runs one Kallichore per window. Workbench runs one per Positron job, and jobs for the same user on different nodes share a home directory.
- No daemon, no database. Coordination is by files only: exclusive create, atomic rename, and a per-session lock file.
- Only Kallichore reads or writes the store. Positron and Workbench go through Kallichore's API. The one exception inside a session directory is the kernel's own subdirectory, which only the kernel reads and writes (apart from `variables.json`, see the protocol spec section 6).

## 2. Location

Given to Kallichore with `--suspend-dir <path>`. With no flag the feature is off: suspend endpoints return an error and the store is never created.

A client can move a running server to another store by setting `suspend_dir` in the server configuration. The change is refused while the server is suspending or resuming a session. Sessions in the previous store stay there, and the server forgets the suspended sessions whose records are not in the new store; moving records between stores is up to the client.

| Host | Path passed |
|---|---|
| Positron Desktop, Remote SSH | `<supervisor extension global storage>/suspended-sessions`, or the `kernelSupervisor.suspend.location` setting. Under Remote SSH this is on the remote host. |
| Workbench | `$POSITRON_SUSPEND_DIR`, default `<positron user-data-dir>/suspended-sessions`, on the user's shared home. |

Kallichore creates the directory if missing, mode `0700`. If it exists and is not owned by the current user, or is group- or world-accessible, Kallichore refuses to use it and logs why. Suspend is then off, and `suspend_disabled` errors give the reason in `details`.

## 3. Layout

```
<store>/
  store.json
  sessions/
    <session_id>/
      session.json          the record (section 4)
      lock                  present while a supervisor is working on this session (section 6)
      kernel-<n>/           kernel-owned data, generation n (1, 2, ...)
        variables.json      written by the kernel; passed through to clients
        ...                 anything else the kernel writes
  tmp/                      scratch for atomic writes; safe to delete anything older than 1 hour
```

- `<session_id>` is the Kallichore session id. It MUST match `[A-Za-z0-9._-]{1,128}`; a session whose id does not match cannot be suspended.
- Files are mode `0600`, directories `0700`.
- **Generations.** Each suspend writes into a new `kernel-<n>` directory. `session.json.kernel_dir` names the current one. A session that is suspended again while still restoring gets `kernel-<n+1>` next to `kernel-<n>` (same filesystem, so the kernel can move files across, protocol spec 4.4); the old one is deleted once the new suspend is recorded.

`store.json`:

```json
{ "version": 1, "created": "2026-12-09T18:00:00Z" }
```

## 4. `session.json`

```jsonc
{
  "version": 1,
  "session_id": "r-4f2a9c",
  "state": "suspending" | "suspended" | "resuming",
  "reason": "user" | "idle" | "shutdown" | "host",

  // ownership
  "workspace_id": "file:///home/u/proj", // from NewSession.workspace_key (the client's workspace key, not the MCP workspace id); null means no folder
  "instance_id": "8f3k2m1x",         // from --instance-id; null on desktop
  "client_metadata": { },            // opaque JSON from the client; returned verbatim, never parsed

  // how to start it again (fallback; clients normally send a fresh launch spec on resume)
  "launch": {
    "argv": [], "env": [ { "action": "replace", "name": "X", "value": "1" } ],
    "working_directory": "/home/u/proj", "username": "u",
    "interrupt_mode": "signal", "protocol_version": "5.3", "connection_timeout": 30,
    "startup_environment": "none", "startup_environment_arg": null
  },

  // descriptive
  "language": "r", "display_name": "R 4.5.1",
  "session_mode": "console", "notebook_uri": null,
  "input_prompt": "> ", "continuation_prompt": "+ ",
  "kernel_info": { },                // last kernel_info_reply content

  // times, RFC 3339 UTC
  "created": "...", "last_used": "...", "suspended_at": "...",

  // data
  "kernel_dir": "kernel-1",
  "previous_kernel_dir": null,       // only while a restoring session is suspended again: the generation it was restoring from
  "disk_bytes": 123456789,           // size of kernel_dir, measured by Kallichore after suspend
  "memory_bytes_at_suspend": 3400000000,   // last resource sample before suspend; null if unknown
  "object_count": 42,
  "skipped": [ { "name": "con", "type": "PqConnection", "reason": "..." } ],

  // resume bookkeeping
  "resume_attempts": 0,
  "last_error": null,
  "restore": null                    // while resuming: last known restore totals (plan section 3)
}
```

Field rules:

- `working_directory` in `launch` is the kernel's working directory at suspend time, not at creation.
- `launch.env` is the session's current `VarAction` list, not the resolved environment. Secrets that the client injects at start are therefore re-supplied by the client on resume, not stored. The MCP URL and token variables are never stored.
- `last_used` is the later of the last execution and the last client connection.
- Unknown fields MUST be preserved when a record is rewritten.
- A record with `version` greater than the reader supports is listed as present (id, sizes from the filesystem) but cannot be resumed or modified by that reader, only deleted on explicit user request. It is never cleaned up automatically.

## 5. States and recovery

State lives in `session.json.state`. Every transition is made by the lock holder.

| From | To | When |
|---|---|---|
| (none) | `suspending` | Suspend accepted. Directory and `kernel-<n>` created, lock taken. |
| `suspending` | `suspended` | Kernel reported success **and** the kernel process has exited. `disk_bytes` measured. Lock released. |
| `suspending` | (deleted) | Suspend failed or was cancelled. First suspend: whole session directory removed. Re-suspend of a restoring session: only `kernel-<n+1>` removed and the record reverts to `resuming` on `kernel-<n>`. |
| `suspended` | `resuming` | Resume requested. Lock taken, `resume_attempts` incremented. |
| `resuming` | (deleted) | Kernel reported `restore_complete` with status `ok`. Session directory removed, lock released. |
| `resuming` | `suspended` | Kernel failed to start, kernel exited before `restore_complete`, or restore ended `partial` and the session was later shut down. `last_error` set. Lock released. |
| `suspended` | (deleted) | Explicit delete, sweep, or expiry. Requires the lock. |

A session that is `resuming` and whose kernel is alive is a live session; its record stays `resuming` (with the lock held and refreshed) until restore completes.

**Crash recovery.** Whenever a supervisor lists the store, and at startup, for each record with no lock or a stale lock (section 6):

| Found | Action |
|---|---|
| `suspending`, only generation | Delete the session directory. The kernel never finished, and it died with its supervisor. |
| `suspending`, with an older complete generation | Delete the newer generation, set `state: suspended` on the older one. |
| `resuming` | Set `state: suspended`, `last_error: "Interrupted while resuming"`. |
| `suspended` | Nothing. |
| Directory without a readable `session.json` | Leave it for 1 hour (it may be mid-creation), then delete. |

Recovery actions take the lock like any other transition.

## 6. Locking

`lock` is a JSON file:

```json
{ "server_id": "…uuid…", "pid": 12345, "host": "node-3", "acquired": "…", "heartbeat": "…" }
```

- **Acquire**: create `lock` with exclusive-create (`O_CREAT|O_EXCL`; `CREATE_NEW` on Windows). If it exists, the session is in use unless the lock is stale.
- **Hold**: rewrite `heartbeat` every 10 seconds (write temp, rename over `lock`).
- **Release**: delete `lock`.
- **Stale** if any of:
  - `host` equals this host and `pid` is not running, or is running but is not a Kallichore with that `server_id` (check via the server's own socket/pid file where possible; pid reuse is otherwise accepted as a rare false "in use");
  - `heartbeat` is older than 60 seconds, regardless of host.
- **Take over a stale lock**: rename `lock` to `lock.stale.<uuid>`. Exactly one contender's rename succeeds; the others get "not found" and retry from Acquire. The winner deletes the renamed file, then acquires normally.
- A supervisor that finds its own lock missing or replaced (checked at each heartbeat) MUST stop working on the session, log loudly, and treat the session as lost to another owner.
- Locks are per session. There is no store-wide lock.

Host name is `gethostname()`. Clock skew between nodes sharing a home directory must stay well under 60 seconds; document this for Workbench.

## 7. Writing safely

- `session.json`, `lock` and `store.json` are always written as: write `<store>/tmp/<uuid>`, `fsync`, rename onto the target, `fsync` the parent directory (skip the directory sync on Windows).
- Before recording `suspended`, Kallichore `fsync`s nothing inside `kernel-<n>`; the kernel is required to have flushed its own files (protocol spec 3.4).
- Deleting a session directory: rename it to `<store>/tmp/<uuid>.deleted` first, then remove recursively. A crash mid-delete leaves garbage only in `tmp/`.

## 8. Listing

`GET /sessions` returns live sessions plus one entry per record in the store with `state: suspended` (all workspaces, all instances), built only from `session.json`. Records locked by another live supervisor are included with their recorded state, so a second window can show "suspending" or "resuming elsewhere".

Cache: keep parsed records keyed by path and `session.json` mtime; rescan `sessions/` when its mtime changes or every 5 seconds while a client is polling.

Filtering by `workspace_id` and `instance_id` is the client's job.

## 9. Quota and disk space

- `used_bytes` = sum of `disk_bytes` over all records, plus the measured size of any generation currently being written.
- `max_bytes` from `--suspend-max-size` or server configuration. Default 5 GiB.
- **Before a suspend**: refuse with a `cache_full` blocker if `used_bytes + estimate > max_bytes`, and with `disk_full` if the filesystem's free space is less than `estimate` plus a 5% margin. `estimate` is the kernel's `estimate_bytes`.
- **During a suspend**: pass the kernel `max_bytes - used_bytes` as its budget, and measure the generation directory every 5 seconds; cancel if it exceeds the budget.
- With several supervisors suspending at once, each checks independently and the quota can be overshot by one session per supervisor. Accepted.
- Nothing is ever deleted to make room.

`GET /suspend_store` returns `{ path, used_bytes, max_bytes, free_disk_bytes, session_count }`.

## 10. Deletion

| Trigger | What is deleted |
|---|---|
| `DELETE /sessions/{id}` on a suspended session | That session. |
| Restore completed with `ok` | That session. |
| `POST /suspend_store/sweep {live_instance_ids}` | Every `suspended` record whose `instance_id` is non-null and not in the list. Records with a null `instance_id` are never swept. |
| Expiry (`suspend_expire_days` > 0; default 0) | `suspended` records whose `last_used` is older than the limit. Runs at supervisor start and daily. |

All require the session lock. A record locked by a live supervisor is skipped.

## 11. Reassigning (adopt)

`POST /sessions/{id}/reassign {workspace_id, client_metadata}`: under the lock, rewrite `workspace_id`, set `instance_id` to the caller's, replace `client_metadata`. Only for `state: suspended`.

## 12. Platform notes

- **Windows**: exclusive create and rename-over-existing are both available (`CREATE_NEW`, `MoveFileEx` with replace). A rename fails if another process has the file open without share-delete; open `lock` and `session.json` only briefly.
- **NFS**: exclusive create is reliable on NFSv3 and later. Rename is atomic. Do not rely on `flock`.
- **Path length**: session ids are client-chosen; the 128-character limit keeps paths under common limits.

## 13. Versioning

`store.json.version` and each `session.json.version` start at 1. A supervisor that finds a higher `store.json.version` treats the store as read-only: it lists what it can and refuses suspend, resume and delete, with a clear error naming the versions. Adding optional fields does not bump the version.
