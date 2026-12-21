# Kernel suspend protocol, version 1

Companion to `suspend-store.md`.

Status: version 1, implemented by Kallichore with `--suspend-dir`.

The words MUST, SHOULD and MAY are used in the RFC 2119 sense.

## 1. Model

- **Suspend**: the kernel writes everything it needs to rebuild its user-visible state into a directory, then is shut down by the supervisor.
- **Resume**: the supervisor starts a new kernel process the normal way, then asks it to restore from that directory.
- **Restore is lazy.** After the first restore step every saved object exists as a *pending* object that loads on first use. A background loader loads the rest between user requests.
- The kernel owns the contents and format of the directory. The supervisor never reads it, with one exception: `variables.json` (section 6).
- The supervisor owns the directory's lifetime. The kernel never deletes it.

## 2. Advertising support

A kernel that implements this protocol MUST include the string `"suspend"` in `kernel_info_reply.content.supported_features`.

A supervisor MUST NOT send the messages below to a kernel that does not advertise it.

A kernel MAY omit the feature in situations where it cannot suspend at all (for example Python embedded in another process).

## 3. Messages

Four new message types on the **control** channel and four on **IOPub**.

| Type | Channel | Direction |
|---|---|---|
| `suspend_request` / `suspend_reply` | control | supervisor → kernel / kernel → supervisor |
| `restore_request` / `restore_reply` | control | supervisor → kernel / kernel → supervisor |
| `suspend_progress`, `suspend_complete` | IOPub | kernel → supervisor |
| `restore_progress`, `restore_complete` | IOPub | kernel → supervisor |

General rules:

- Every control request MUST be answered promptly (target: under 1 second). The reply means "understood and accepted", never "finished". Long work is reported on IOPub.
- Every request carries `"version": 1`. A kernel that does not support the version replies `status: "error"` with `error: "unsupported_version"`.
- The kernel MAY emit the usual IOPub `status: busy/idle` pair around a control request. Supervisors MUST NOT treat those as session status changes.
- All paths are absolute, on a filesystem local to the kernel process.
- All byte counts are **bytes on disk** unless the field name says otherwise.

### 3.1 `suspend_request`

```jsonc
{
  "version": 1,
  "action": "check" | "start" | "cancel",
  "path": "/abs/dir",              // start only. Exists, is empty, mode 0700.
  "max_bytes": 5368709120,         // start only. Optional budget for the directory.
  "unserializable": "skip" | "block"   // check and start. Default "skip".
}
```

### 3.2 `suspend_reply`

```jsonc
{
  "status": "ok" | "error",
  "error": "...",                  // when status is error and there are no blockers
  "blockers": [                    // may be non-empty with status "error"
    { "kind": "prompt", "message": "R is waiting for input", "objects": [] }
  ],
  "estimate_bytes": 123456789,     // check and start: rough size of what would be written
  "object_count": 42               // check and start
}
```

Blocker kinds a kernel may report:

| Kind | Meaning |
|---|---|
| `busy` | Executing user code. |
| `prompt` | Waiting for input, or stopped in a debugger. |
| `unserializable` | Objects that cannot be saved. Reported as a blocker only when the request says `"unserializable": "block"`. `objects` lists their names. |
| `other` | Anything else. `message` MUST be readable by an end user. |

Per action:

- **`check`**: MUST be cheap. No serialization and no deep traversal of large objects. `estimate_bytes` MAY be an in-memory size. With `"unserializable": "block"` the kernel SHOULD report objects it can recognize as unserializable by type without walking them; it is allowed to miss some.
- **`start`**: `status: "ok"` means the kernel accepted and will begin at its next safe point (for example the next top-level prompt). If the kernel can already tell it cannot start, it replies `error` with blockers and does nothing.
- **`cancel`**: always `ok`. If a suspend is in progress the kernel stops at the next object boundary, deletes what it wrote, and emits `suspend_complete` with `status: "cancelled"`. If none is in progress it is a no-op. A cancel MUST also work when the save was accepted but has not reached its safe point yet.

### 3.3 `suspend_progress` (IOPub)

`parent_header` MUST be the header of the `suspend_request` with action `start`.

```jsonc
{
  "objects_done": 3, "objects_total": 42,
  "bytes_done": 1048576,           // bytes written so far; may be an estimate
  "current": "df"                  // name of the object being written, if any
}
```

- The kernel MUST emit one `suspend_progress` when it actually begins saving (this is how the supervisor knows the safe point was reached).
- It SHOULD emit one per object, and at least every 10 seconds while a single large object is being written. A helper thread that watches the output file size is an acceptable way to do that.

### 3.4 `suspend_complete` (IOPub, terminal)

Same parent as `suspend_progress`. Exactly one is emitted per accepted `start`.

```jsonc
{
  "status": "ok" | "error" | "cancelled",
  "error": "...",
  "bytes": 123456789,              // total written
  "object_count": 42,              // objects saved
  "skipped": [
    { "name": "con", "type": "PqConnection", "reason": "Database connections cannot be saved" }
  ],
  "blockers": [ ]                  // set when status is error because of blockers found during the save
}
```

Requirements:

- On `ok`, the directory is complete and self-contained, and all files are flushed.
- On `error` or `cancelled`, the kernel MUST have removed what it wrote (the directory itself stays) and MUST be fully usable, with its in-memory state untouched.
- With `"unserializable": "block"`, finding an unserializable object during the save is an `error` with an `unserializable` blocker. With `"skip"`, the object goes in `skipped` and the save continues.
- A failure to save one object for any other reason (for example a pickling error) is treated the same as unserializable: `skip` or `block`.
- If the directory would exceed `max_bytes`, the kernel stops with `error: "max_bytes_exceeded"`.
- After emitting `ok`, the kernel MUST NOT run further user code. It answers any `execute_request` with `status: "error"`, `ename: "SessionSuspended"`. It then waits for `shutdown_request`.

### 3.5 `restore_request`

```jsonc
{
  "version": 1,
  "action": "prepare" | "load" | "pause" | "discard",
  "path": "/abs/dir",              // prepare only
  "names": ["df", "model"]         // load and discard: optional
}
```

### 3.6 `restore_reply`

```jsonc
{
  "status": "ok" | "error",
  "error": "...",
  "warnings": [ "Package 'sf' is not installed; objects that need it may fail to load" ],
  "total_bytes": 123456789,        // prepare: bytes of all saved objects
  "total_objects": 42,             // prepare
  "loaded_bytes": 1048576,         // prepare: already loaded eagerly (see below)
  "loaded_objects": 30             // prepare
}
```

Per action:

- **`prepare`**: sent once, after the new kernel has answered `kernel_info_request` and before any user code. The kernel:
  1. Restores process-level state it saved: working directory, environment variables the user changed, library and module search paths, options, loaded packages or imported modules, random number state, execution counter.
  2. Makes every saved object *pending*: visible by name to tools (section 5), and loaded on first use by user code.
  3. SHOULD load small objects right away, smallest first, within a small budget (suggested: 250 ms or 16 MB, whichever comes first), so that in a typical session only large objects are ever pending.
  4. Replies. Unlike other requests, `prepare` MAY take as long as step 1 needs (loading packages can take seconds). It MUST NOT wait for large objects.

  Problems in step 1 (missing package, missing directory) are `warnings`, not errors. `status: "error"` is only for a directory that cannot be read at all, or an incompatible format; the kernel then stays usable and empty.
- **`load`**: start or continue background loading. With `names`, those objects (and whatever they depend on) go to the front of the queue. Without `names`, the kernel loads everything still pending, in an order of its choosing (suggested: smallest first). Loading MUST happen one object at a time, and between objects the kernel MUST process any waiting shell requests first.
- **`pause`**: stop background loading after the current object. Pending objects stay pending and still load on first use.
- **`discard`**: drop the named pending objects, or all pending objects when `names` is absent, without loading them. Their names disappear from the session.

`load`, `pause` and `discard` before a successful `prepare` reply `error: "not_prepared"`.

### 3.7 `restore_progress` (IOPub)

`parent_header` MUST be the header of the `restore_request` with action `prepare`, for every progress message for the life of the restore, including loads triggered by user code and by later `load` requests. The supervisor keeps one listener for that message id.

```jsonc
{
  "name": "df",
  "state": "loading" | "loaded" | "failed" | "discarded",
  "bytes": 104857600,              // size of this object on disk
  "error": "...",                  // failed only
  "loaded_bytes": 524288000,       // running totals after this event
  "loaded_objects": 31,
  "failed_objects": 0,
  "pending_objects": 11
}
```

- `loading` is emitted before an object starts to load, `loaded` or `failed` after.
- Objects loaded eagerly during `prepare` do not need individual messages; the reply's `loaded_*` totals cover them.
- `discarded` is also emitted when user code replaces or deletes a pending name before it loads.
- A `failed` object stays in the session as a failed entry: using it raises an error that says it could not be restored and why. Its file MUST be left in place.

### 3.8 `restore_complete` (IOPub, terminal)

Same parent. Emitted once, when no object is pending any more (every object is loaded, failed or discarded).

```jsonc
{
  "status": "ok" | "partial",      // partial: at least one failed
  "failed": [ { "name": "model", "error": "there is no package called 'xgboost'" } ]
}
```

After `ok` the kernel no longer needs the directory. After `partial` it does not need it either, but the supervisor keeps it so the user can retry in a fixed environment.

## 4. Sequences

### 4.1 Suspend

```
supervisor                         kernel
  suspend_request{check}     ─▶
                             ◀─    suspend_reply{ok, estimate_bytes}
  (supervisor checks quota, creates the directory)
  suspend_request{start,path}─▶
                             ◀─    suspend_reply{ok}
                             ◀─    suspend_progress{0/42}           (safe point reached)
                             ◀─    suspend_progress{...}  × N
                             ◀─    suspend_complete{ok}
  shutdown_request           ─▶
                             ◀─    shutdown_reply, process exits
```

Supervisor obligations:

- Hold back queued `execute_request`s from the moment `start` is sent.
- If no `suspend_progress` arrives within 15 seconds of the reply, send `cancel` and report the session as busy.
- Treat the suspend as stalled only if **both** no message has arrived **and** the directory has not grown for 5 minutes. Then send `cancel`; if neither `suspend_progress` nor `suspend_complete` arrives within 30 seconds, report failure and leave the kernel running. A kernel can only stop between objects, and its heartbeat shows it is alive while it finishes the current one.
- After `suspend_complete{ok}`, send `shutdown_request{restart: false}`; if the process is still alive after 10 seconds, kill it.
- Never kill a kernel whose suspend did not complete with `ok`.

### 4.2 Resume

```
supervisor                         kernel (new process)
  kernel_info_request        ─▶
                             ◀─    kernel_info_reply
  restore_request{prepare}   ─▶
                             ◀─    restore_reply{ok, totals}
  (session is now usable; frontend attaches)
  restore_request{load}      ─▶
                             ◀─    restore_reply{ok}
                             ◀─    restore_progress{loading} / {loaded}  × N
                             ◀─    restore_complete{ok}
  (supervisor deletes the directory)
```

- If the kernel process exits before `restore_complete`, the supervisor MUST keep the directory and treat the session as still suspended.
- The supervisor MAY skip `load` (on-demand only) and MAY send `pause` at any time (for example on low memory).

### 4.3 Interrupt

An `interrupt_request` (or interrupt signal) that arrives while the background loader is loading an object MUST abort that object, leave it pending, and pause background loading as if `pause` had been sent. It emits no `failed` message. An interrupt during a load triggered by user code aborts the user's code as usual and leaves the object pending.

An interrupt during a suspend is ignored by the save; use `cancel`.

### 4.4 Suspending a session that is still restoring

A `suspend_request{start}` may arrive while objects are still pending from an earlier restore. The new directory MUST be self-contained. For each pending object the kernel MAY either load it and save it again, or move or hard-link its files from the old directory into the new one. The supervisor guarantees the two directories are siblings on the same filesystem. Failed objects are carried over as failed.

## 5. What a pending object must look like

These rules are what make lazy restore usable. They apply to kernels that implement Positron's variables comm; other kernels should follow the spirit.

- A pending object is reported in `list`, `refresh` and `update` using the **record saved at suspend time**: real `kind`, `display_type`, `display_value`, `type_info`, `size`, `length`, `has_children`, `has_viewer`. It is never reported as a promise, a placeholder type, or `kind: "lazy"`.
- The record carries one extra optional field, `load_state`: `"pending"`, `"loading"` or `"failed"`. Absent or `null` means loaded (Ark's generated Rust serializes `None` as `null`).
- `inspect` of a pending object's first level is answered from saved children without loading it.
- `inspect` at deeper levels, `view`, `clipboard_format` and `query_table_summary` load the object, then answer normally.
- User code that refers to a pending object gets the real object. It MUST NOT see a placeholder value, and MUST NOT get a "not defined" error for a name that is pending. How this is achieved is up to the kernel (promises in R; loading before the cell runs in Python).
- Completions SHOULD include pending names and their saved children without loading them.
- When an object finishes loading, the kernel sends a normal variables `update` for it.

## 6. `variables.json`

The one file in the kernel's directory that the supervisor reads. It lets a frontend show a suspended session's variables with no kernel running. The supervisor passes it through to clients without interpreting it.

Path: `<path>/variables.json`. Written by the kernel before `suspend_complete{ok}`. Optional: a kernel with nothing to show may omit it.

```jsonc
{
  "version": 1,
  "variables": [
    {
      // a Positron variables-comm `Variable` record, exactly as the comm would send it
      "access_key": "df", "display_name": "df", "display_value": "[1000 rows x 5 columns] <data.frame>",
      "display_type": "data.frame [1000, 5]", "type_info": "data.frame",
      "size": 48000, "kind": "table", "length": 5,
      "has_children": true, "has_viewer": true, "is_truncated": false, "updated_time": 0,
      // extensions used only in this file
      "disk_bytes": 20480,
      "children": [ /* first-level Variable records, at most 100 */ ],
      "children_truncated": false
    }
  ]
}
```

The kernel SHOULD use the same data for its own pending-object display after `prepare`.

## 7. What a kernel should save

Not normative; a checklist.

- Every user-visible top-level object, including hidden ones the language needs (in R, dot-names in the global environment).
- Enough to keep shared references between top-level objects shared.
- Working directory; environment variables the user changed (diff against a snapshot taken at kernel start); search paths; options; loaded packages or imported modules; random number state; execution counter.
- A manifest with the language version, package versions, serializer versions and per-object size and status.

Not expected to survive: connections, external pointers, open files, sockets, locks, threads, child processes, debugger state, comms (data viewers, plots, help). Console history belongs to the frontend.

## 8. Security

Loading a suspend directory executes code with the user's privileges. Kernels MUST only restore from the path given by the supervisor. Supervisors MUST create the directory with mode `0700` inside a store the user owns (see the store spec) and MUST NOT place it in a project or shared directory.

## 9. Conformance checklist

A kernel conforms if, with a test supervisor:

1. `kernel_info_reply` lists `"suspend"`.
2. `check` replies within 1 second on a session holding a multi-gigabyte object.
3. `start` on an idle session produces progress, then `suspend_complete{ok}`, and the kernel then refuses execution and exits on `shutdown_request`.
4. `start` while executing either replies with a `busy` blocker or accepts and begins only after the execution finishes; a `cancel` before it begins yields `suspend_complete{cancelled}`.
5. `cancel` mid-save leaves an empty directory and a working kernel with all objects intact.
6. An unserializable object is skipped under `skip` and blocks under `block`.
7. In a new process, `prepare` then user code that reads a pending object returns the original value.
8. `load` loads everything and ends with `restore_complete{ok}`; shell requests sent meanwhile are answered between objects.
9. `pause` stops background loading; on-demand loading still works.
10. Interrupt during a background load leaves the object pending and pauses.
11. A corrupted object file yields `failed` for that object only, and `restore_complete{partial}`.
12. Two variables that referred to the same object before suspend still do after restore.
13. Reassigning a pending name before it loads yields `discarded`, and the new value is kept.
14. Suspend during an incomplete restore produces a directory that restores fully on its own.
