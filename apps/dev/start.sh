#!/bin/sh
set -eu
volume=${1:?Pass an existing volume UUID}
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
docker build -t hydra-dev:pilot "$dir"
exec hydra service start "$dir/t3.yaml" "$volume"
