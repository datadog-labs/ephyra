#!/usr/bin/env bash
# The only command the campaign agent may run (ci/campaign/README.md). It runs a test of the
# pull request's tree (`head`) or of the base (`base`) as the unprivileged user `untrusted`,
# with an empty environment, on a copy of the tree: the pull request's code never runs where
# it could read the agent's API key.
#
#   ci/campaign/run.sh head|base [--seed N] [--scale N] <cargo test arguments...>
#
# --seed and --scale set EPHYRA_CONTRACT_SEED and EPHYRA_CONTRACT_SCALE for the run.
set -euo pipefail
side=${1:?usage: run.sh head|base <cargo test arguments>}
shift
case "$side" in
  head) src="$GITHUB_WORKSPACE/pr" ;;
  base) src="$GITHUB_WORKSPACE" ;;
  *) echo "run.sh: the first argument is head or base" >&2; exit 2 ;;
esac
seed= scale=
while [ $# -gt 0 ]; do
  case "$1" in
    --seed) seed=${2:?--seed takes a number}; shift 2 ;;
    --scale) scale=${2:?--scale takes a number}; shift 2 ;;
    *) break ;;
  esac
done
[[ "$seed$scale" =~ ^[0-9]*$ ]] || { echo "run.sh: --seed and --scale take numbers" >&2; exit 2; }
dst=/home/untrusted/$side
sudo rsync -a --delete --exclude target --exclude .git --exclude pr --exclude campaign "$src/" "$dst/"
sudo chown -R untrusted:untrusted "$dst"
pass=()
[ -n "$seed" ] && pass+=("EPHYRA_CONTRACT_SEED=$seed")
[ -n "$scale" ] && pass+=("EPHYRA_CONTRACT_SCALE=$scale")
quoted=$(printf ' %q' "$@")
exec sudo -u untrusted env -i HOME=/home/untrusted PATH=/home/untrusted/.cargo/bin:/usr/bin:/bin \
  CARGO_TARGET_DIR=/home/untrusted/target-$side "${pass[@]}" \
  bash -c "cd $dst && timeout 900 cargo test$quoted"
