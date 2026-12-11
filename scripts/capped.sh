#!/bin/sh
# Run a command under a hard memory cap (no swap) and a timeout, so a runaway
# build or test is killed quickly instead of swapping the machine.
exec timeout "${CAP_TIMEOUT:-900}" systemd-run --user --scope --quiet \
  -p MemoryMax="${CAP_MEM:-6G}" -p MemorySwapMax=0 "$@"
