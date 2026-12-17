#!/usr/bin/env bash
# Reproduces the manual real-file acceptance checks for direct and relay modes.
set +x

if (( BASH_VERSINFO[0] < 5 )); then
  printf 'acceptance_b: Bash 5 or newer is required\n' >&2
  exit 1
fi

set -euo pipefail
umask 077

die() {
  printf 'acceptance_b: ERROR: %s\n' "$*" >&2
  exit 1
}

for tool in cp dd touch mkdir mktemp mkfifo find sort xargs sha256sum cmp diff stat grep rm; do
  command -v "$tool" >/dev/null 2>&1 || die "required command not found: $tool"
done

self=${BASH_SOURCE[0]}
case "$self" in
  */*) script_dir=${self%/*} ;;
  *) script_dir=$(pwd -P) ;;
esac
repo_dir=$(cd -- "$script_dir/.." && pwd -P)
cd -- "$repo_dir"

[[ -f "$repo_dir/Cargo.toml" ]] || die "run from a phrase-ferry repository"
[[ -f "$repo_dir/README.md" ]] || die "README.md is missing"

bin="$repo_dir/target/release/phrase-ferry"
[[ -x "$bin" ]] || die "release binary is missing; run cargo build --locked --release first"

work_dir=""
direct_pid=""
relay_sender_pid=""
relay_pid=""
COMPLETE_LINE=""

on_exit() {
  local status
  status=$?
  trap - EXIT INT TERM
  set +e
  set +x
  unset -v phrase

  if [[ -n "$direct_pid" ]] && kill -0 "$direct_pid" 2>/dev/null; then
    kill "$direct_pid" 2>/dev/null
    wait "$direct_pid" 2>/dev/null
  fi
  if [[ -n "$relay_sender_pid" ]] && kill -0 "$relay_sender_pid" 2>/dev/null; then
    kill "$relay_sender_pid" 2>/dev/null
    wait "$relay_sender_pid" 2>/dev/null
  fi
  if [[ -n "$relay_pid" ]] && kill -0 "$relay_pid" 2>/dev/null; then
    kill "$relay_pid" 2>/dev/null
    wait "$relay_pid" 2>/dev/null
  fi

  if [[ -n "$work_dir" && -d "$work_dir" ]]; then
    rm -rf -- "$work_dir"
  fi
  exit "$status"
}

trap on_exit EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

get_complete() {
  local log=$1
  local -a lines=()
  mapfile -t lines < <(grep '^Complete ' -- "$log" || true)
  (( ${#lines[@]} == 1 )) || die "expected exactly one Complete line"
  COMPLETE_LINE=${lines[0]}
}

parse_complete() {
  local line=$1
  local expect_files=$2
  local expect_dirs=$3
  local expect_bytes=$4
  local re='^Complete files=([0-9]+) dirs=([0-9]+) bytes=([0-9]+) resumed=0 transferred=([0-9]+) sha256=([0-9a-f]{64})$'

  [[ "$line" =~ $re ]] || die "malformed Complete line"
  local got_files=${BASH_REMATCH[1]}
  local got_dirs=${BASH_REMATCH[2]}
  local got_bytes=${BASH_REMATCH[3]}
  local got_transferred=${BASH_REMATCH[4]}

  [[ "$got_files" == "$expect_files" ]] || die "unexpected Complete file count"
  [[ "$got_dirs" == "$expect_dirs" ]] || die "unexpected Complete directory count"
  [[ "$got_bytes" == "$expect_bytes" ]] || die "unexpected Complete byte count"
  [[ "$got_transferred" == "$expect_bytes" ]] || die "unexpected Complete transferred byte count"
}

work_dir=$(mktemp -d)

mkdir -p -- \
  "$work_dir/source/空目录" \
  "$work_dir/source/sub dir" \
  "$work_dir/direct" \
  "$work_dir/via"

cp -- "$repo_dir/README.md" "$work_dir/source/说明.md"
cp -- "$bin" "$work_dir/source/sub dir/program.bin"
touch -- "$work_dir/source/zero" "$work_dir/source/.hidden"
dd if=/dev/urandom of="$work_dir/source/sub dir/random.bin" bs=1M count=32 status=none

direct_bytes=$(stat -c '%s' -- "$work_dir/source/说明.md")

# Direct transfer: one real file over loopback.
coproc DIRECT_SEND {
  exec "$bin" send "$work_dir/source/说明.md" -y 2>"$work_dir/direct-send.err"
}
direct_pid=$DIRECT_SEND_PID

unset -v phrase
if ! IFS= read -r phrase <&"${DIRECT_SEND[0]}"; then
  die "direct send produced no phrase"
fi
[[ "$phrase" == d/* ]] || die "direct send returned an unexpected phrase"

recv_status=0
printf '%s\n' "$phrase" | "$bin" receive --phrase-stdin -y -o "$work_dir/direct" \
  >"$work_dir/direct-recv.out" 2>"$work_dir/direct-recv.err" || recv_status=$?
unset -v phrase
(( recv_status == 0 )) || die "direct receive exited with status $recv_status"

send_status=0
wait "$direct_pid" || send_status=$?
direct_pid=""
(( send_status == 0 )) || die "direct send exited with status $send_status"
unset -v DIRECT_SEND DIRECT_SEND_PID 2>/dev/null || true

[[ ! -s "$work_dir/direct-recv.out" ]] || die "direct receive wrote to stdout"

get_complete "$work_dir/direct-send.err"
direct_send_complete=$COMPLETE_LINE
get_complete "$work_dir/direct-recv.err"
direct_recv_complete=$COMPLETE_LINE
[[ "$direct_send_complete" == "$direct_recv_complete" ]] || die "direct Complete lines differ"
parse_complete "$direct_send_complete" 1 0 "$direct_bytes"

[[ -f "$work_dir/direct/说明.md" ]] || die "direct output file is missing"
cmp -s -- "$work_dir/source/说明.md" "$work_dir/direct/说明.md" || die "direct file content differs"

src_hash_line=$(sha256sum -- "$work_dir/source/说明.md")
dst_hash_line=$(sha256sum -- "$work_dir/direct/说明.md")
src_hash=${src_hash_line%% *}
dst_hash=${dst_hash_line%% *}
[[ "$src_hash" == "$dst_hash" ]] || die "direct SHA-256 mismatch"

direct_extra=$(find "$work_dir/direct" -mindepth 1 -maxdepth 1 ! -name '说明.md' -print -quit)
[[ -z "$direct_extra" ]] || die "unexpected item in direct output directory"

printf 'acceptance_b: direct transfer verified\n'

file_sizes=()
mapfile -t file_sizes < <(stat -c '%s' -- \
  "$work_dir/source/说明.md" \
  "$work_dir/source/sub dir/program.bin" \
  "$work_dir/source/zero" \
  "$work_dir/source/.hidden" \
  "$work_dir/source/sub dir/random.bin")
(( ${#file_sizes[@]} == 5 )) || die "could not stat all relay source files"

relay_bytes=0
for size in "${file_sizes[@]}"; do
  relay_bytes=$((relay_bytes + size))
done

# Relay transfer: a complete directory through a real local relay process.
coproc RELAY_PROC {
  exec "$bin" relay --listen 127.0.0.1:0 2>"$work_dir/relay.err"
}
relay_pid=$RELAY_PROC_PID

unset -v ready
if ! IFS= read -r ready <&"${RELAY_PROC[0]}"; then
  die "relay did not report a listening endpoint"
fi
[[ "$ready" == "LISTEN 127.0.0.1:"* ]] || die "unexpected relay listening line"
endpoint=${ready#LISTEN }
[[ "$endpoint" =~ ^127\.0\.0\.1:[1-9][0-9]*$ ]] || die "invalid relay endpoint"

mkfifo -- "$work_dir/one-shot"
"$bin" send "$work_dir/source" --relay "$endpoint" -y \
  >"$work_dir/one-shot" 2>"$work_dir/relay-send.err" &
relay_sender_pid=$!

unset -v phrase
phrase_fd=""
exec {phrase_fd}<"$work_dir/one-shot"
if ! IFS= read -r phrase <&"$phrase_fd"; then
  die "relay send produced no phrase"
fi
[[ "$phrase" == r/* ]] || die "relay send returned an unexpected phrase"

recv_status=0
printf '%s\n' "$phrase" | "$bin" receive --phrase-stdin -y -o "$work_dir/via" \
  >"$work_dir/relay-recv.out" 2>"$work_dir/relay-recv.err" || recv_status=$?
unset -v phrase
(( recv_status == 0 )) || die "relay receive exited with status $recv_status"

send_status=0
wait "$relay_sender_pid" || send_status=$?
relay_sender_pid=""
(( send_status == 0 )) || die "relay send exited with status $send_status"

extra=""
if IFS= read -r extra <&"$phrase_fd"; then
  die "relay send wrote extra stdout"
fi
exec {phrase_fd}<&-
phrase_fd=""

[[ ! -s "$work_dir/relay-recv.out" ]] || die "relay receive wrote to stdout"

get_complete "$work_dir/relay-send.err"
relay_send_complete=$COMPLETE_LINE
get_complete "$work_dir/relay-recv.err"
relay_recv_complete=$COMPLETE_LINE
[[ "$relay_send_complete" == "$relay_recv_complete" ]] || die "relay Complete lines differ"
parse_complete "$relay_send_complete" 5 3 "$relay_bytes"

[[ -d "$work_dir/via/source" ]] || die "relay output root is missing"
via_extra=$(find "$work_dir/via" -mindepth 1 -maxdepth 1 ! -name source -print -quit)
[[ -z "$via_extra" ]] || die "unexpected item in relay output directory"

(
  cd -- "$work_dir/source" &&
  find . -type f -print0 | sort -z | xargs -0 sha256sum
) >"$work_dir/hashes" || die "could not build external hash list"

(
  cd -- "$work_dir/via/source" &&
  sha256sum -c "$work_dir/hashes"
) >"$work_dir/hash-check.log" || die "external SHA-256 verification failed"

diff -r -- "$work_dir/source" "$work_dir/via/source" >/dev/null || die "directory trees differ"

leftover=$(find "$work_dir/direct" "$work_dir/via" -name '.phrase-ferry-*.part' -print -quit)
[[ -z "$leftover" ]] || die "staging directory was left behind"

kill -0 "$relay_pid" 2>/dev/null || die "relay exited after serving one pair"
kill "$relay_pid" 2>/dev/null || die "could not stop relay"
wait "$relay_pid" 2>/dev/null || true
relay_pid=""
unset -v RELAY_PROC RELAY_PROC_PID 2>/dev/null || true

printf 'acceptance_b: relay transfer verified\n'
printf 'acceptance_b: PASS\n'
