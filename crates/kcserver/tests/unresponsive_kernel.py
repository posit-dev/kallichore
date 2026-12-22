#
# unresponsive_kernel.py
#
# Copyright (C) 2026 Posit Software, PBC. All rights reserved.
# Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
#

"""
A kernel that accepts connections but never answers.

Usage: unresponsive_kernel.py CONNECTION_FILE [SECONDS [PID_FILE]]

It exits after SECONDS. It writes its process ID to PID_FILE, or runs ipykernel
instead if that file exists.
"""

import json
import os
import sys
import time

import zmq

KINDS = {
    "shell": zmq.ROUTER,
    "control": zmq.ROUTER,
    "stdin": zmq.ROUTER,
    "iopub": zmq.PUB,
    "hb": zmq.REP,
}

if len(sys.argv) > 3:
    if os.path.exists(sys.argv[3]):
        from ipykernel.kernelapp import launch_new_instance

        launch_new_instance(argv=["-f", sys.argv[1]])
        sys.exit()
    with open(sys.argv[3], "w") as f:
        f.write(str(os.getpid()))

with open(sys.argv[1]) as f:
    info = json.load(f)
sockets = [zmq.Context.instance().socket(kind) for kind in KINDS.values()]
for name, socket in zip(KINDS, sockets):
    socket.bind(f"tcp://{info['ip']}:{info[name + '_port']}")
time.sleep(float(sys.argv[2]) if len(sys.argv) > 2 else 60)
os._exit(1)
