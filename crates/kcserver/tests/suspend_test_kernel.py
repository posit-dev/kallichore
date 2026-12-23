#
# suspend_test_kernel.py
#
# Copyright (C) 2026 Posit Software, PBC. All rights reserved.
# Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
#

"""
An IPython kernel that implements the suspend protocol (doc/suspend-protocol.md)
simply, for Kallichore's integration tests.

Each top-level variable is pickled to its own file. After `prepare`, saved
variables are pending: a cell loads the ones it mentions before it runs, and
`load` loads the rest in the background.

Environment variables make it misbehave on purpose:

- SUSPEND_TEST_SAVE_DELAY: seconds to wait after saving each object.
- SUSPEND_TEST_HANG: "1" to accept `start` but never begin saving.
- SUSPEND_TEST_IGNORE_CHECK_ONCE: "1" to leave the first `check` unanswered.
- SUSPEND_TEST_FAIL_ONCE: "1" to fail the first save.
- SUSPEND_TEST_EXIT_DELAY: seconds to wait before exiting after a suspend.
- SUSPEND_TEST_DIE_ON_SAVE: "1" to exit after saving the first object.
- SUSPEND_TEST_ESTIMATE: the `estimate_bytes` to report.
- SUSPEND_TEST_PREPARE_DELAY: seconds to wait before answering `prepare`.
- SUSPEND_TEST_LOAD_DELAY: seconds to wait before loading each object.
- SUSPEND_TEST_DIE_ON_LOAD: the name of an object whose load exits the kernel.
"""

import _thread
import asyncio
import json
import os
import pickle
import re
import shutil
import time
import types

from ipykernel.ipkernel import IPythonKernel
from ipykernel.kernelapp import IPKernelApp

ENV = os.environ.get


class SuspendTestKernel(IPythonKernel):
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.control_handlers["suspend_request"] = self.suspend_request
        self.control_handlers["restore_request"] = self.restore_request
        self.suspended = False
        self.cancel = False
        self.saving = None
        self.prepare_parent = None
        self.dir = None
        self.pending = {}
        self.failed = {}
        self.partial_sent = False
        self.totals = {"loaded_bytes": 0, "loaded_objects": 0}
        self.paused = True
        self.loader = None

        # A comm target whose open keeps the shell busy, like a slow frontend comm
        comm_open = self.shell_handlers["comm_open"]

        def slow_comm_open(stream, ident, msg):
            if msg["content"].get("target_name") == "suspend_test_slow":
                time.sleep(3)
            return comm_open(stream, ident, msg)

        self.shell_handlers["comm_open"] = slow_comm_open

    @property
    def kernel_info(self):
        info = super().kernel_info
        info["supported_features"] = info.get("supported_features", []) + ["suspend"]
        return info

    def reply(self, stream, ident, parent, msg_type, content):
        self.session.send(stream, msg_type, content, parent, ident)

    def publish(self, parent, msg_type, content):
        self.session.send(
            self.iopub_socket, msg_type, content, parent=parent, ident=self._topic(msg_type)
        )

    def user_variables(self):
        hidden = self.shell.user_ns_hidden
        return {
            name: value
            for name, value in self.shell.user_ns.items()
            if not name.startswith("_")
            and name not in hidden
            and not isinstance(value, types.ModuleType)
        }

    def unpicklable(self):
        names = []
        for name, value in self.user_variables().items():
            try:
                pickle.dumps(value)
            except Exception:
                names.append(name)
        return names

    def _send_interrupt_children(self):
        # ipykernel ignores interrupt messages on Windows
        if os.name == "nt":
            _thread.interrupt_main()
        else:
            super()._send_interrupt_children()

    # --- Suspend ---

    async def suspend_request(self, stream, ident, parent):
        content = parent["content"]
        action = content.get("action")
        if action == "cancel":
            self.cancel = True
            self.reply(stream, ident, parent, "suspend_reply", {"status": "ok"})
            return

        if (
            action == "check"
            and ENV("SUSPEND_TEST_IGNORE_CHECK_ONCE") == "1"
            and not getattr(self, "ignored_check", False)
        ):
            self.ignored_check = True
            return

        variables = self.user_variables()
        blockers = []
        if content.get("unserializable") == "block":
            names = self.unpicklable()
            if names:
                blockers.append(
                    {"kind": "unserializable", "message": "Objects cannot be saved", "objects": names}
                )
        estimate = int(ENV("SUSPEND_TEST_ESTIMATE", sum(len(repr(v)) for v in variables.values())))
        reply = {
            "status": "error" if blockers else "ok",
            "blockers": blockers,
            "estimate_bytes": estimate,
            "object_count": len(variables),
        }
        self.reply(stream, ident, parent, "suspend_reply", reply)
        if action == "start" and not blockers:
            self.cancel = False
            self.saving = asyncio.ensure_future(self.save(parent, content))

    async def save(self, parent, content):
        path = content["path"]
        block = content.get("unserializable") == "block"

        def complete(status, **extra):
            self.publish(parent, "suspend_complete", {"status": status, **extra})

        def clear():
            for entry in os.listdir(path):
                full = os.path.join(path, entry)
                shutil.rmtree(full) if os.path.isdir(full) else os.remove(full)

        if ENV("SUSPEND_TEST_FAIL_ONCE") == "1" and not getattr(self, "failed_once", False):
            self.failed_once = True
            complete("error", error="failing once on purpose")
            return

        if ENV("SUSPEND_TEST_HANG") == "1":
            while not self.cancel:
                await asyncio.sleep(0.1)
            complete("cancelled")
            return

        # Objects still pending from an earlier restore move across as files
        names = list(self.user_variables().items())
        total = len(names) + len(self.pending)
        self.publish(parent, "suspend_progress", {"objects_done": 0, "objects_total": total, "bytes_done": 0})
        manifest = []
        skipped = []
        written = 0
        for i, (name, value) in enumerate(names):
            if self.cancel:
                clear()
                complete("cancelled")
                return
            try:
                data = pickle.dumps(value)
            except Exception as e:
                if block:
                    clear()
                    complete(
                        "error",
                        error="unserializable",
                        blockers=[{"kind": "unserializable", "message": str(e), "objects": [name]}],
                    )
                    return
                skipped.append({"name": name, "type": type(value).__name__, "reason": str(e)})
                continue
            file = f"{i}.pkl"
            with open(os.path.join(path, file), "wb") as f:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
            manifest.append({"name": name, "file": file, "bytes": len(data)})
            written += len(data)
            if ENV("SUSPEND_TEST_DIE_ON_SAVE") == "1":
                os._exit(1)
            self.publish(
                parent,
                "suspend_progress",
                {"objects_done": i + 1, "objects_total": total, "bytes_done": written, "current": name},
            )
            await asyncio.sleep(float(ENV("SUSPEND_TEST_SAVE_DELAY", "0")))
        for name, entry in self.pending.items():
            file = f"p-{entry['file']}"
            shutil.copy(os.path.join(self.dir, entry["file"]), os.path.join(path, file))
            manifest.append({**entry, "name": name, "file": file})
            written += entry["bytes"]

        with open(os.path.join(path, "manifest.json"), "w") as f:
            json.dump({"objects": manifest, "cwd": os.getcwd()}, f)
        variables = [
            {
                "access_key": e["name"], "display_name": e["name"], "display_value": "",
                "display_type": "", "type_info": "", "size": e["bytes"], "kind": "other",
                "length": 0, "has_children": False, "has_viewer": False,
                "is_truncated": False, "updated_time": 0, "disk_bytes": e["bytes"],
            }
            for e in manifest
        ]
        with open(os.path.join(path, "variables.json"), "w") as f:
            json.dump({"version": 1, "variables": variables}, f)
        self.suspended = True
        complete("ok", bytes=written, object_count=len(manifest), skipped=skipped)

    def do_shutdown(self, restart):
        if self.suspended:
            time.sleep(float(ENV("SUSPEND_TEST_EXIT_DELAY", "0")))
        return super().do_shutdown(restart)

    async def do_execute(self, code, *args, **kwargs):
        if self.suspended:
            return {
                "status": "error", "ename": "SessionSuspended",
                "evalue": "The session was suspended", "traceback": [],
                "execution_count": self.execution_count,
            }
        for name in list(self.pending):
            if re.search(rf"\b{re.escape(name)}\b", code):
                self.load_one(name)
        return await super().do_execute(code, *args, **kwargs)

    # --- Restore ---

    async def restore_request(self, stream, ident, parent):
        content = parent["content"]
        action = content.get("action")
        if action == "prepare":
            self.prepare(stream, ident, parent, content["path"])
            return
        if self.prepare_parent is None:
            self.reply(stream, ident, parent, "restore_reply", {"status": "error", "error": "not_prepared"})
            return
        self.reply(stream, ident, parent, "restore_reply", {"status": "ok"})
        names = content.get("names")
        if action == "load":
            self.paused = False
            if self.loader is None or self.loader.done():
                self.loader = asyncio.ensure_future(self.load_all(names))
        elif action == "pause":
            self.paused = True
        elif action == "discard":
            for name in names or list(self.pending) + list(self.failed):
                if self.pending.pop(name, None) or self.failed.pop(name, None):
                    self.progress(name, "discarded", 0)
            self.check_complete()

    def prepare(self, stream, ident, parent, path):
        time.sleep(float(ENV("SUSPEND_TEST_PREPARE_DELAY", "0")))
        try:
            with open(os.path.join(path, "manifest.json")) as f:
                manifest = json.load(f)
        except Exception as e:
            self.reply(stream, ident, parent, "restore_reply", {"status": "error", "error": str(e)})
            return
        warnings = []
        try:
            os.chdir(manifest["cwd"])
        except OSError:
            warnings.append(f"Working directory {manifest['cwd']} is missing")
        self.dir = path
        self.prepare_parent = parent
        self.pending = {e["name"]: e for e in manifest["objects"]}
        self.reply(
            stream, ident, parent, "restore_reply",
            {
                "status": "ok", "warnings": warnings,
                "total_bytes": sum(e["bytes"] for e in manifest["objects"]),
                "total_objects": len(manifest["objects"]),
                "loaded_bytes": 0, "loaded_objects": 0,
            },
        )
        self.check_complete()

    def progress(self, name, state, size, error=None):
        content = {
            "name": name, "state": state, "bytes": size, **self.totals,
            "failed_objects": len(self.failed), "pending_objects": len(self.pending),
        }
        if error:
            content["error"] = error
        self.publish(self.prepare_parent, "restore_progress", content)

    def load_one(self, name):
        entry = self.pending.pop(name, None) or self.failed.pop(name, {}).get("entry")
        if entry is None:
            return
        self.progress(name, "loading", entry["bytes"])
        if ENV("SUSPEND_TEST_DIE_ON_LOAD") == name:
            time.sleep(0.5)  # let the progress message out
            os._exit(1)
        try:
            with open(os.path.join(self.dir, entry["file"]), "rb") as f:
                self.shell.user_ns[name] = pickle.load(f)
        except Exception as e:
            self.failed[name] = {"error": str(e), "entry": entry}
            self.progress(name, "failed", entry["bytes"], str(e))
        else:
            self.totals["loaded_bytes"] += entry["bytes"]
            self.totals["loaded_objects"] += 1
            self.progress(name, "loaded", entry["bytes"])
        self.check_complete()

    async def load_all(self, first):
        order = list(first or []) + sorted(self.pending, key=lambda n: self.pending[n]["bytes"])
        for name in order:
            if self.paused:
                return
            await asyncio.sleep(float(ENV("SUSPEND_TEST_LOAD_DELAY", "0")))
            if not self.paused:
                self.load_one(name)

    def check_complete(self):
        if self.pending or self.prepare_parent is None:
            return
        failed = [{"name": n, "error": f["error"]} for n, f in self.failed.items()]
        if failed and self.partial_sent:
            return
        self.publish(
            self.prepare_parent, "restore_complete",
            {"status": "partial" if failed else "ok", "failed": failed},
        )
        # After `partial` the restore goes on until no failed object remains
        self.partial_sent = bool(failed)
        if not failed:
            self.prepare_parent = None


if __name__ == "__main__":
    IPKernelApp.launch_instance(kernel_class=SuspendTestKernel)
