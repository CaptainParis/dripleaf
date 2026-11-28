#!/usr/bin/env bash
# Reproduce the whole benchmark: check out the three builds, get the server
# jars, build, run the micro benches, make the worlds, run the server bench,
# and write results/RESULTS.md.
#
#   ./run.sh            everything
#   ./run.sh STEP...    only some steps: trees jars build micro worlds server zenith summary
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
#   ZENITH_N    accounts per run in the ZenithProxy comparison [1 5]
#   ZENITH_ROWS rows of it [plain proxy zenith-java zenith-native]
#   ZENITH_RECONNECTS_1, ZENITH_RECONNECTS_N  kick cycles with 1 / more accounts [100, 30]
#   ATTACH_ROWS, ATTACH_CYCLES  the attach bench [direct proxy zenith-java zenith-native, 10]
#   JAVA_ZENITH java for ZenithProxy's JVM build (21 or newer) [JAVA_1214]
#   PROXY_BIN   the bench binary with the passthrough proxy, if built elsewhere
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

# ---- the ZenithProxy comparison (step zenith) ----
#
# Per account: the same scenario for a plain Dripleaf bot, a Dripleaf bot with
# its passthrough proxy listening (nobody attached), and ZenithProxy (JVM and
# native builds), with ZENITH_N accounts each (Dripleaf: one process for all;
# Zenith: one process per account). Then the attach bench: a scripted client
# joins each proxy ATTACH_CYCLES times. Every run is in a network namespace
# with nothing but loopback (unshare -rn), checked before the run.
ZENITH_VERSION=3.8.2
ZENITH_JAR_URL=https://github.com/rfresh2/ZenithProxy/releases/download/3.8.2%2Bjava.1.21.4/ZenithProxy.jar
ZENITH_JAR_SHA256=e1c6590d6b307d0144928f1d6d10e31606659450c5186829694f44bc444d1fd5
ZENITH_ZIP_URL=https://github.com/rfresh2/ZenithProxy/releases/download/3.8.2%2Blinux.1.21.4/ZenithProxy.zip
ZENITH_ZIP_SHA256=6aa92f57074018b3afbf67ca9ed966be6b3cee5ddf85a2a842160990486c2dbb
ZENITH_N=${ZENITH_N:-1 5}
ZENITH_ROWS=${ZENITH_ROWS:-plain proxy zenith-java zenith-native}
ZENITH_RECONNECTS_1=${ZENITH_RECONNECTS_1:-100}
ZENITH_RECONNECTS_N=${ZENITH_RECONNECTS_N:-30}
ATTACH_ROWS=${ATTACH_ROWS:-direct proxy zenith-java zenith-native}
ATTACH_CYCLES=${ATTACH_CYCLES:-10}
JAVA_ZENITH=${JAVA_ZENITH:-$JAVA_1214}
# the flags ZenithProxy's own launcher starts the JVM build with
ZENITH_JAVA_OPTS=${ZENITH_JAVA_OPTS:--XX:+IgnoreUnrecognizedVMOptions -XX:+UnlockExperimentalVMOptions -XX:+UseG1GC -Xms32m -XX:MinHeapFreeRatio=10 -XX:MaxHeapFreeRatio=20 -XX:G1PeriodicGCInterval=30000 -XX:TrimNativeHeapInterval=30000 -XX:+PerfDisableSharedMem -Xmx300M}
ZENITH_NATIVE_OPTS=${ZENITH_NATIVE_OPTS:--Xmx225M}
# extra scenario options for both drivers, for quick checks only
# (e.g. "--idle 5 --move-steps 2 --after-move 5")
ZENITH_SCENARIO_ARGS=${ZENITH_SCENARIO_ARGS:-}
EXT=$HERE/scripts/external.py
CLIENT_BIN=$WORK/target/attach-client/release/attach-client
PLAIN_BIN=$WORK/target/bench-dripleaf/release/dripleaf-bench
# the bench binary with the passthrough proxy; built from the dripleaf tree's
# dripleaf-proxy crate unless PROXY_BIN names one built elsewhere
PROXY_BIN=${PROXY_BIN:-$WORK/target/bench-dripleaf-proxy/release/dripleaf-bench}

sha256_ok() { [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]; }

zenith_get() {
  mkdir -p "$WORK/zenith/java" "$WORK/zenith/linux"
  local jar=$WORK/zenith/java/ZenithProxy.jar zip=$WORK/zenith/ZenithProxy-linux.zip
  if ! sha256_ok "$jar" "$ZENITH_JAR_SHA256"; then
    log "downloading ZenithProxy $ZENITH_VERSION (JVM build)"
    curl -fsSL -o "$jar.part" "$ZENITH_JAR_URL"
    sha256_ok "$jar.part" "$ZENITH_JAR_SHA256" || { echo "sha256 mismatch for $jar"; exit 1; }
    mv "$jar.part" "$jar"
  fi
  if ! sha256_ok "$zip" "$ZENITH_ZIP_SHA256"; then
    log "downloading ZenithProxy $ZENITH_VERSION (native build)"
    curl -fsSL -o "$zip.part" "$ZENITH_ZIP_URL"
    sha256_ok "$zip.part" "$ZENITH_ZIP_SHA256" || { echo "sha256 mismatch for $zip"; exit 1; }
    mv "$zip.part" "$zip"
  fi
  [ -x "$WORK/zenith/linux/ZenithProxy" ] || python3 -I -m zipfile -e "$zip" "$WORK/zenith/linux/"
  chmod +x "$WORK/zenith/linux/ZenithProxy"
}

zenith_build() {
  ln -sfn "$WORK/trees" "$HERE/trees"
  local b
  for b in dripleaf attach-client dripleaf-proxy; do
    if [ "$b" = dripleaf-proxy ]; then
      # a PROXY_BIN given from outside is used as it is
      [ "$PROXY_BIN" = "$WORK/target/bench-dripleaf-proxy/release/dripleaf-bench" ] || continue
      if [ ! -d "$WORK/trees/dripleaf/dripleaf-proxy" ]; then
        log "no dripleaf-proxy crate in the dripleaf tree: skipping the proxy rows"
        continue
      fi
    fi
    [ -f "$HERE/builds/$b/Cargo.lock" ] || cp "$WORK/trees/dripleaf/Cargo.lock" "$HERE/builds/$b/Cargo.lock"
    log "building $b"
    local t=bench-$b
    [ "$b" = attach-client ] && t=attach-client
    (cd "$HERE/builds/$b" && cargo_ build --release -j "$JOBS" --target-dir "$WORK/target/$t")
  done
}

# start N ZenithProxy instances of build $2 (zenith-java or zenith-native)
# for the server at $GAME, in run dir $1; sets ZPIDS ZBINDS ZGCLOGS
start_zeniths() {
  local dir=$1 row=$2 n=$3 i zd name bind channel
  ZPIDS=() ZBINDS=() ZGCLOGS=()
  channel=$([ "$row" = zenith-java ] && echo java.1.21.4 || echo linux.1.21.4)
  for i in $(seq 0 $((n - 1))); do
    name=$(printf 'bench%02d' "$i") zd=$dir/zen$i bind=$(python3 -I "$MC" freeport)
    python3 -I "$EXT" zenith-config "$zd" "$channel" "$ZENITH_VERSION+$channel" "$name" "$GAME" "$bind"
    if [ "$row" = zenith-java ]; then
      # shellcheck disable=SC2086
      (cd "$zd" && exec "$JAVA_ZENITH" $ZENITH_JAVA_OPTS -Xlog:gc:file="$zd/gc.log":time \
        -jar "$WORK/zenith/java/ZenithProxy.jar" < /dev/null > "$zd/console.log" 2>&1) &
      ZGCLOGS+=("$zd/gc.log")
    else
      # shellcheck disable=SC2086
      (cd "$zd" && exec "$WORK/zenith/linux/ZenithProxy" $ZENITH_NATIVE_OPTS < /dev/null > "$zd/console.log" 2>&1) &
    fi
    ZPIDS+=($!) ZBINDS+=("$bind")
    # the same spacing as the bench binary's joins
    sleep 0.2
  done
}

stop_pids() {
  local p
  for p in "$@"; do kill "$p" 2>/dev/null || true; done
  for _ in $(seq 60); do
    local alive=0
    for p in "$@"; do kill -0 "$p" 2>/dev/null && alive=1; done
    [ $alive = 0 ] && return 0
    sleep 0.5
  done
  for p in "$@"; do kill -9 "$p" 2>/dev/null || true; done
}

# a fresh run dir with the world, the namespace check, and the server
zenith_prepare() {
  local name=$1 dir=$WORK/servers/$1
  rm -rf "$dir"; mkdir -p "$dir" "$RESULTS/raw"
  cp -a "$WORK/worlds/1.21.4/world" "$dir/world"
  if ! python3 -I "$EXT" netcheck > "$RESULTS/raw/$name.netcheck" 2>&1; then
    cat "$RESULTS/raw/$name.netcheck"
    echo "outbound traffic is not blocked in the namespace; not running $name"
    exit 1
  fi
  start_server "$dir" 1.21.4
}

zenith_finish() {
  local name=$1 rc=$2 dir=$WORK/servers/$1 i
  stop_server
  echo "$rc" > "$RESULTS/raw/$name.exit"
  cp "$dir/console.log" "$RESULTS/raw/$name.console.log"
  for i in "$dir"/zen*; do
    [ -d "$i" ] || continue
    cp "$i/gc.log" "$RESULTS/raw/$name.$(basename "$i").gc.log" 2>/dev/null || true
  done
  log "run $name exit $rc"
  rm -rf "$dir/world"
}

# one steady-state run (inside the namespace): row $1, $2 accounts, repeat $3
zenith_one() {
  local row=$1 n=$2 rep=$3 name=steady-$1-n$2-r$3 dir=$WORK/servers/steady-$1-n$2-r$3 rc=0 reconnects
  reconnects=$([ "$n" = 1 ] && echo "$ZENITH_RECONNECTS_1" || echo "$ZENITH_RECONNECTS_N")
  log "steady-state run $name"
  zenith_prepare "$name"
  case $row in
    plain|proxy)
      local bin=$PLAIN_BIN build=dripleaf extra=()
      if [ "$row" = proxy ]; then
        # an empty allow file: the listeners are up, nobody may attach
        : > "$dir/allow.txt"
        bin=$PROXY_BIN build=dripleaf-proxy
        extra=(--attach-allow "$dir/allow.txt" --attach-port "$(python3 -I "$MC" freeport)")
      fi
      # shellcheck disable=SC2086
      timeout 3600 "$bin" --build "$build" --mc 1.21.4 --n "$n" --rep "$rep" \
        --server "127.0.0.1:$GAME" --rcon "127.0.0.1:$RCON" --rcon-password bench \
        --reconnects "$reconnects" --spots "$SPOTS" --spot-x0 "$SPOT_X0" --spot-spacing "$SPOT_SPACING" \
        "${extra[@]}" $ZENITH_SCENARIO_ARGS --out "$RESULTS/raw/$name.json" \
        > "$dir/bench.stdout" 2> "$RESULTS/raw/$name.log" || rc=$?
      ;;
    zenith-java|zenith-native)
      start_zeniths "$dir" "$row" "$n"
      local names
      names=$(for i in $(seq 0 $((n - 1))); do printf 'bench%02d\n' "$i"; done | paste -sd,)
      # shellcheck disable=SC2086
      timeout 3600 python3 -I "$EXT" scenario --pids "$(IFS=,; echo "${ZPIDS[*]}")" --names "$names" \
        --rcon "$RCON" --out "$RESULTS/raw/$name.json" --build "$row" --rep "$rep" \
        --reconnects "$reconnects" --spots "$SPOTS" --spot-x0 "$SPOT_X0" --spot-spacing "$SPOT_SPACING" \
        --gclogs "$(IFS=,; echo "${ZGCLOGS[*]}")" $ZENITH_SCENARIO_ARGS 2> "$RESULTS/raw/$name.log" || rc=$?
      stop_pids "${ZPIDS[@]}"
      ;;
  esac
  zenith_finish "$name" "$rc"
}

# one attach run (inside the namespace): row $1, repeat $2
attach_one() {
  local row=$1 rep=$2 name=attach-$1-r$2 dir=$WORK/servers/attach-$1-r$2 rc=0 target account=bench00 pids=""
  log "attach run $name"
  zenith_prepare "$name"
  local bot=""
  case $row in
    direct)
      # the reference: the client joins the server itself
      target=127.0.0.1:$GAME account=""
      ;;
    proxy)
      local port
      port=$(python3 -I "$MC" freeport)
      python3 -I "$EXT" offline-uuid attach00 > "$dir/allow.txt"
      "$PROXY_BIN" --build dripleaf-proxy --mc 1.21.4 --n 1 --rep "$rep" \
        --server "127.0.0.1:$GAME" --rcon "127.0.0.1:$RCON" --rcon-password bench \
        --settle 5 --idle 0 --move-steps 0 --after-move 0 --reconnects 0 --hold 7200 \
        --attach-allow "$dir/allow.txt" --attach-port "$port" --out "$RESULTS/raw/$name.bot.json" \
        > "$dir/bench.stdout" 2> "$dir/bot.log" &
      bot=$! target=127.0.0.1:$port pids=$bot
      ;;
    zenith-java|zenith-native)
      start_zeniths "$dir" "$row" 1
      target=127.0.0.1:${ZBINDS[0]} pids=${ZPIDS[0]}
      ;;
  esac
  timeout 1800 "$CLIENT_BIN" --target "$target" --rcon "127.0.0.1:$RCON" --rcon-password bench \
    --account "$account" --name attach00 --label "$row" --rep "$rep" --cycles "$ATTACH_CYCLES" \
    --pids "$pids" --view "$VIEW" --out "$RESULTS/raw/$name.json" 2> "$RESULTS/raw/$name.log" || rc=$?
  [ -n "$bot" ] && stop_pids "$bot"
  [ "$row" = zenith-java ] || [ "$row" = zenith-native ] && stop_pids "${ZPIDS[@]}"
  zenith_finish "$name" "$rc"
}

# run "$@" in a new network namespace that has only loopback
in_netns() {
  ${SERVER_LOCK:+flock "$SERVER_LOCK"} unshare -rn "$0" _netns "$@"
}

zenith_done() { [ "${RESUME:-0}" = 1 ] && [ "$(cat "$RESULTS/raw/$1.exit" 2>/dev/null)" = 0 ]; }

step_zenith() {
  zenith_get
  zenith_build
  local rep n row have_proxy=1
  [ -x "$PROXY_BIN" ] || { have_proxy=0; log "no proxy bench binary at $PROXY_BIN: proxy rows skipped"; }
  for rep in $(seq "$REPS"); do
    for n in $ZENITH_N; do
      for row in $ZENITH_ROWS; do
        [ "$row" = proxy ] && [ $have_proxy = 0 ] && continue
        zenith_done "steady-$row-n$n-r$rep" && { log "keeping steady-$row-n$n-r$rep"; continue; }
        in_netns zenith_one "$row" "$n" "$rep"
      done
    done
  done
  for rep in $(seq "$REPS"); do
    for row in $ATTACH_ROWS; do
      [ "$row" = proxy ] && [ $have_proxy = 0 ] && continue
      zenith_done "attach-$row-r$rep" && { log "keeping attach-$row-r$rep"; continue; }
      in_netns attach_one "$row" "$rep"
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
    echo "java_zenith=$("$JAVA_ZENITH" -version 2>&1 | head -1)"
    echo "zenith=$ZENITH_VERSION (java.1.21.4 and linux.1.21.4 builds)"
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
  _netns) shift; ip link set lo up; "$@"; exit ;;
esac

steps=("$@")
[ ${#steps[@]} -gt 0 ] || steps=(trees jars build micro worlds server zenith summary)
t0=$(date +%s)
for s in "${steps[@]}"; do
  log "step $s"
  "step_$s"
done
log "all done in $(( ($(date +%s) - t0) / 60 )) min"
