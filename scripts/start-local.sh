#!/usr/bin/env bash
# Start a transient user service. No installed unit or boot-time activation.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."

unit=${RLURMD_UNIT:-rlurmd}
bin="$PWD/target/release/rlurmd"
cargo build --release --locked --target-dir "$PWD/target"

if timeout 2 "$bin" ls >/dev/null 2>&1; then
    echo "A daemon is already serving $HOME/.rlurmd. Leaving it alone." >&2
    exit 1
fi

# Run a separate copy so later builds can't replace the live daemon's binary,
# which it re-executes to sample metrics for each job.
daemon_bin="$PWD/target/rlurmd-daemon"
install -m 755 "$bin" "$daemon_bin"

env_args=(--setenv="HOME=$HOME")
if [[ -v CUDA_VISIBLE_DEVICES ]]; then
    env_args+=(--setenv="CUDA_VISIBLE_DEVICES=$CUDA_VISIBLE_DEVICES")
fi

systemd-run --user --unit="$unit" --collect \
    -p Type=exec -p Delegate=yes -p KillMode=mixed -p TimeoutStopSec=30s \
    "${env_args[@]}" "$daemon_bin" daemon --dir /data/rlurmd \
    --cores 16 --reserve-cores 2 --memory 24 --gpus "${RLURMD_GPUS:-1}" \
    --delegated --enforce-memory --pids-limit 512

# Starting the executable doesn't guarantee CUDA and cgroup setup succeeded.
for _ in {1..30}; do
    systemctl --user is-active --quiet "$unit.service" || break
    if timeout 7 "$bin" ls >/dev/null 2>&1; then
        echo "Ready. List jobs with $bin ls"
        echo "Logs: journalctl --user -u $unit -f"
        echo "Stop: systemctl --user stop $unit"
        exit 0
    fi
    sleep 0.1
done

echo "Could not confirm readiness. Check journalctl --user -u $unit -n 30" >&2
exit 1
