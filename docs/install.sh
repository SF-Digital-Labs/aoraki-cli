#!/bin/sh
# The installer lives at https://cli.aoraki.cloud/install.sh (one copy, kept
# with the service that serves it). This address still works: it runs that.
set -eu
curl --proto '=https' --tlsv1.2 -fsSL https://cli.aoraki.cloud/install.sh | sh -s -- "$@"
