#!/bin/bash
# Compatibility with the previous command.
exec bash "$(dirname "$0")/build_mac.sh" "$@"
