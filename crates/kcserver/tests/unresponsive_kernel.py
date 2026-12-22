#
# unresponsive_kernel.py
#
# Copyright (C) 2026 Posit Software, PBC. All rights reserved.
# Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
#

"""A kernel that accepts connections but never answers."""

import json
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

with open(sys.argv[1]) as f:
    info = json.load(f)
sockets = [zmq.Context.instance().socket(kind) for kind in KINDS.values()]
for name, socket in zip(KINDS, sockets):
    socket.bind(f"tcp://{info['ip']}:{info[name + '_port']}")
time.sleep(60)
