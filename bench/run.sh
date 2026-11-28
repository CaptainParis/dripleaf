#!/usr/bin/env bash
# Reproduce the whole benchmark: check out the three builds, get the server
# jars, build, run the micro benches, make the worlds, run the server bench,
# and write results/RESULTS.md.
#
#   ./run.sh            everything
#   ./run.sh STEP...    only some steps: trees jars build micro worlds server summary
#
# Settings (environment variables, defaults in brackets):
#   WORK        where trees, jars, build output, servers and results go [./work]
#   REPO        git repo holding all three revisions [the repo this script is in]
#   REPS        repeats of every server run [2]
#   N           bots in the big run [20]; a 1-bot run always runs as well
#   RECONNECTS  kick and rejoin cycles in the big run [100]
#   JOBS        cargo -j [12]
#   CARGO_LOCK  if set, every cargo command runs under `flock $CARGO_LOCK`
#   SERVER_LOCK if set, every server run runs under `flock $SERVER_LOCK`
#   JAVA_1214   java for the 1.21.4 server [java 21 if found, else java]
#   JAVA_262    java for the 26.2 server (needs 25 or newer) [java]
#   RESUME      1 to keep server runs that already finished [0]
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
WORK=${WORK:-$HERE/work}
RESULTS=${RESULTS:-$WORK/results}
REPO=${REPO:-$(git -C "$HERE" rev-parse --show-toplevel 2>/dev/null || true)}
UPSTREAM_URL=${UPSTREAM_URL:-https://github.com/azalea-rs/azalea}
REPS=${REPS:-2}
N=${N:-20}
RECONNECTS=${RECONNECTS:-100}
JOBS=${JOBS:-12}
SEED=${SEED:-20241203}
VIEW=${VIEW:-7}
if [ -z "${JAVA_1214:-}" ]; then
  JAVA_1214=java
  for j in /usr/lib/jvm/java-21-openjdk/bin/java /usr/lib/jvm/java-21-openjdk-amd64/bin/java /usr/lib/jvm/temurin-21-jdk/bin/java; do
    [ -x "$j" ] && JAVA_1214=$j && break
  done
fi
JAVA_262=${JAVA_262:-java}
MC=$HERE/scripts/mc.py
BUILDS=(upstream-1.21.4 upstream-26.2 dripleaf)

# build -> git revision, Minecraft version, toolchain for the tree's own benches
rev_of()  { case $1 in upstream-1.21.4) echo "${REV_UPSTREAM_1214:-v0.11.0+mc1.21.4}";; upstream-26.2) echo "${REV_UPSTREAM_262:-0d38e0dc}";; dripleaf) echo "${REV_DRIPLEAF:-HEAD}";; esac; }
mc_of()   { case $1 in upstream-26.2) echo 26.2;; *) echo 1.21.4;; esac; }
tc_of()   { sed -n 's/^channel *= *"\(.*\)"/\1/p' "$HERE/builds/$1/rust-toolchain.toml"; }
java_of() { case $1 in 26.2) echo "$JAVA_262";; *) echo "$JAVA_1214";; esac; }
cargo_() { ${CARGO_LOCK:+flock "$CARGO_LOCK"} cargo "$@"; }
log() { echo "[$(date +%H:%M:%S)] $*"; }

# official server jars (Mojang piston-data), checked by sha1
JAR_URL_1214=https://piston-data.mojang.com/v1/objects/4707d00eb834b446575d89a61a11b5d548d8c001/server.jar
JAR_SHA_1214=4707d00eb834b446575d89a61a11b5d548d8c001
JAR_URL_262=https://piston-data.mojang.com/v1/objects/823e2250d24b3ddac457a60c92a6a941943fcd6a/server.jar
JAR_SHA_262=823e2250d24b3ddac457a60c92a6a941943fcd6a

step_trees() {
  [ -n "$REPO" ] || { echo "set REPO to a git repo with the three revisions"; exit 1; }
  mkdir -p "$WORK/trees"
  for b in "${BUILDS[@]}"; do
    local dir=$WORK/trees/$b rev
    rev=$(rev_of "$b")
    if [ ! -d "$dir" ]; then
      if ! git -C "$REPO" rev-parse -q --verify "$rev^{commit}" >/dev/null; then
        log "fetching $rev from $UPSTREAM_URL"
        git -C "$REPO" fetch "$UPSTREAM_URL" "$rev" || git -C "$REPO" fetch "$UPSTREAM_URL" "refs/tags/$rev:refs/tags/$rev"
      fi
      git -C "$REPO" worktree add --detach "$dir" "$rev"
    fi
    if [ "$b" = upstream-1.21.4 ] && git -C "$dir" apply --check "$HERE/patches/upstream-1.21.4-manifest.patch" 2>/dev/null; then
      # the v0.11.0 tag asks for 0.10.0 of some sibling crates; fix the version strings only
      git -C "$dir" apply "$HERE/patches/upstream-1.21.4-manifest.patch"
    fi
    log "tree $b at $(git -C "$dir" rev-parse --short HEAD)"
  done
  ln -sfn "$WORK/trees" "$HERE/trees"
}

step_jars() {
  mkdir -p "$WORK/jars"
  local v url sha f
  for v in 1214 262; do
    url=JAR_URL_$v sha=JAR_SHA_$v
    f=$WORK/jars/server-$( [ $v = 1214 ] && echo 1.21.4 || echo 26.2 ).jar
    if [ ! -f "$f" ] || [ "$(sha1sum "$f" | cut -d' ' -f1)" != "${!sha}" ]; then
      log "downloading $f"
      curl -fsSL -o "$f.part" "${!url}"
      [ "$(sha1sum "$f.part" | cut -d' ' -f1)" = "${!sha}" ] || { echo "sha1 mismatch for $f"; exit 1; }
      mv "$f.part" "$f"
    fi
  done
}

step_build() {
  ln -sfn "$WORK/trees" "$HERE/trees"
  for b in "${BUILDS[@]}"; do
    # start from the tree's own lock file so dependency versions match it
    [ -f "$HERE/builds/$b/Cargo.lock" ] || cp "$WORK/trees/$b/Cargo.lock" "$HERE/builds/$b/Cargo.lock"
    log "building bench for $b ($(tc_of "$b"))"
    (cd "$HERE/builds/$b" && cargo_ build --release -j "$JOBS" --target-dir "$WORK/target/bench-$b")
  done
}

step_micro() {
  mkdir -p "$RESULTS/raw"
  for b in "${BUILDS[@]}"; do
    log "micro benches for $b"
    JOBS=$JOBS CARGO_LOCK=${CARGO_LOCK:-} "$HERE/scripts/micro.sh" "$b" "$(tc_of "$b")" \
      "$WORK/trees/$b" "$WORK/target/micro-$b" "$RESULTS/raw"
    # the shared benches (benches/shared.rs), same work in every build
    log "shared micro benches for $b"
    rm -rf "$WORK/target/bench-$b/criterion"
    (cd "$HERE/builds/$b" && CARGO_TARGET_DIR="$WORK/target/bench-$b" cargo_ bench -j "$JOBS" --bench shared -- --noplot) \
      > "$RESULTS/raw/shared-$b.log" 2>&1 || log "shared benches FAILED for $b"
    python3 -I "$HERE/scripts/collect_micro.py" "$WORK/target/bench-$b/criterion" "$RESULTS/raw/shared-$b.json" "$b" "$(tc_of "$b")"
  done
}

# write server.properties for a server in $1 with ports $2 (game) $3 (rcon)
props() {
  cat > "$1/server.properties" <<EOF
online-mode=false
server-ip=127.0.0.1
server-port=$2
enable-rcon=true
rcon.port=$3
rcon.password=bench
level-name=world
level-seed=$SEED
view-distance=$VIEW
simulation-distance=$VIEW
spawn-protection=0
gamemode=creative
force-gamemode=true
difficulty=peaceful
spawn-monsters=false
max-players=100
pause-when-empty-seconds=0
enforce-secure-profile=false
sync-chunk-writes=false
network-compression-threshold=256
EOF
  echo eula=true > "$1/eula.txt"
}

# start the server in dir $1 for version $2; sets PID GAME RCON
start_server() {
  local dir=$1 mc=$2
  GAME=$(python3 -I "$MC" freeport); RCON=$(python3 -I "$MC" freeport)
  while [ "$RCON" = "$GAME" ]; do RCON=$(python3 -I "$MC" freeport); done
  props "$dir" "$GAME" "$RCON"
  (cd "$dir" && exec "$(java_of "$mc")" -Xms2G -Xmx4G -jar "$WORK/jars/server-$mc.jar" nogui < /dev/null > console.log 2>&1) &
  PID=$!
  python3 -I "$MC" wait-done "$dir/console.log" 600
  python3 -I "$MC" setup "$RCON" bench > "$dir/setup.log"
}

stop_server() {
  python3 -I "$MC" cmd "$RCON" bench stop > /dev/null 2>&1 || true
  for _ in $(seq 120); do kill -0 "$PID" 2>/dev/null || return 0; sleep 0.5; done
  kill "$PID" 2>/dev/null || true; sleep 2; kill -9 "$PID" 2>/dev/null || true
}

# spots: must match the bench's defaults (spot-x0 2048, spacing 512, 40 spots)
SPOT_X0=2048 SPOT_SPACING=512 SPOTS=40 PREGEN_RADIUS=$((VIEW + 1))

world_one() {
  local mc=$1 dir=$WORK/worlds/$1
  rm -rf "$dir"; mkdir -p "$dir"
  log "generating world for $mc"
  start_server "$dir" "$mc"
  python3 -I "$MC" pregen "$RCON" bench "$SPOT_X0" "$SPOT_SPACING" "$SPOTS" "$PREGEN_RADIUS" | tee "$dir/pregen.log"
  stop_server
  touch "$dir/.done"
}

step_worlds() {
  for mc in 1.21.4 26.2; do
    [ -f "$WORK/worlds/$mc/.done" ] && continue
    ${SERVER_LOCK:+flock "$SERVER_LOCK"} "$0" _world "$mc"
  done
}

# one server run: fresh copy of the world, start server, run bench, stop
run_one() {
  local b=$1 n=$2 rep=$3 mc reconnects
  mc=$(mc_of "$b")
  reconnects=$([ "$n" -gt 1 ] && echo "$RECONNECTS" || echo 0)
  local name=$b-n$n-r$rep dir=$WORK/servers/$b-n$n-r$rep
  rm -rf "$dir"; mkdir -p "$dir"
  cp -a "$WORK/worlds/$mc/world" "$dir/world"
  log "server run $name"
  start_server "$dir" "$mc"
  local rc=0
  timeout 5400 "$WORK/target/bench-$b/release/dripleaf-bench" \
    --build "$b" --mc "$mc" --n "$n" --rep "$rep" \
    --server "127.0.0.1:$GAME" --rcon "127.0.0.1:$RCON" --rcon-password bench \
    --reconnects "$reconnects" --spots "$SPOTS" --spot-x0 "$SPOT_X0" --spot-spacing "$SPOT_SPACING" \
    --out "$RESULTS/raw/server-$name.json" \
    > "$dir/bench.stdout" 2> "$RESULTS/raw/server-$name.log" || rc=$?
  stop_server
  echo "$rc" > "$RESULTS/raw/server-$name.exit"
  cp "$dir/console.log" "$RESULTS/raw/server-$name.console.log"
  log "server run $name exit $rc"
  rm -rf "$dir/world"
}

step_server() {
  mkdir -p "$RESULTS/raw"
  for rep in $(seq "$REPS"); do
    for b in "${BUILDS[@]}"; do
      for n in "$N" 1; do
        # RESUME=1 keeps runs that already finished
        if [ "${RESUME:-0}" = 1 ] && [ "$(cat "$RESULTS/raw/server-$b-n$n-r$rep.exit" 2>/dev/null)" = 0 ]; then
          log "keeping finished run $b-n$n-r$rep"
          continue
        fi
        ${SERVER_LOCK:+flock "$SERVER_LOCK"} "$0" _one "$b" "$n" "$rep"
      done
    done
  done
}

step_machine() {
  mkdir -p "$RESULTS"
  {
    echo "cpu=$(lscpu | sed -n 's/^Model name: *//p' | head -1)"
    echo "cores=$(nproc)"
    echo "mem=$(awk '/MemTotal/ {printf "%.1f GiB", $2/1048576}' /proc/meminfo)"
    echo "kernel=$(uname -r | cut -d- -f1)"
    # a derivative reports the distribution it is based on
    echo "os=$(. /etc/os-release; case " ${ID_LIKE:-} " in *" arch "*) echo "Arch Linux";; *) echo "${NAME:-$(uname -s)}";; esac)"
    for b in "${BUILDS[@]}"; do echo "rustc_$b=$(rustc "+$(tc_of "$b")" -V)"; done
    echo "java_1.21.4=$("$JAVA_1214" -version 2>&1 | head -1)"
    echo "java_26.2=$("$JAVA_262" -version 2>&1 | head -1)"
    for b in "${BUILDS[@]}"; do echo "rev_$b=$(git -C "$WORK/trees/$b" rev-parse --short HEAD 2>/dev/null)"; done
  } > "$RESULTS/machine.txt"
}

step_summary() {
  step_machine
  python3 -I "$HERE/scripts/summarize.py" "$RESULTS" "$WORK/trees" "$WORK/servers"
}

case "${1:-}" in
  _one) run_one "$2" "$3" "$4"; exit ;;
  _world) world_one "$2"; exit ;;
esac

steps=("$@")
[ ${#steps[@]} -gt 0 ] || steps=(trees jars build micro worlds server summary)
t0=$(date +%s)
for s in "${steps[@]}"; do
  log "step $s"
  "step_$s"
done
log "all done in $(( ($(date +%s) - t0) / 60 )) min"
