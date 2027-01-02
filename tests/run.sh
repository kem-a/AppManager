#!/bin/bash
# Runs the test suites, all of them or the named ones:
#   make check                    builds everything first
#   tests/run.sh [suite]...       after it, for a build made in a container
# The sandbox suites need bubblewrap, xdg-dbus-proxy, PyGObject and working FUSE, the
# UI suite gtk4-broadwayd. A suite whose tools are missing reports SKIP.
# APP_MANAGER_TEST_MKSQUASHFS names an mksquashfs elsewhere:
# "toolbox run -c <container> mksquashfs". The desktop suite needs a real one.
set -u
repo=$(realpath "$(dirname "$0")/..")
target=$(realpath "${TARGET:-${CARGO_TARGET_DIR:-$repo/target}}")
export tests=$repo/tests tree=$target/check
logs=$tree/logs

# The layout the Python suites know: <tree>/src/app-manager, tools and data beside it
mkdir -p "$tree/src" "$logs"
ln -f "$target/debug/app-manager" "$tree/src/" || exit 1
for driver in "$target"/debug/*-test "$target/debug/sandbox-workflow-driver"; do
    ln -f "$driver" "$tree/" || exit 1
done
for tool in dwarfs dwarfsextract squashfuse unsquashfs zsync-rs; do
    if [ -f "$target/tools/$tool" ]; then ln -f "$target/tools/$tool" "$tree/"; fi
done
ln -sfn "$target/schemas" "$tree/data"

# A terminal started from an AppImage leaks these
unset APPDIR APPIMAGE
export GSETTINGS_BACKEND=memory GSETTINGS_SCHEMA_DIR=$tree/data PATH=$tree:$PATH

suite() {
    cd "$tree" || return 1
    case $1 in
        /*) # gvfs would write its metadata into the scratch folder during the cleanup
            GIO_USE_VFS=local core-regression-test -p "$1" ;;
        submission) apphub-submission-test ;;
        ui) python3 "$tests/apphub_ui_test.py" "$tree/apphub-ui-test" "$tree/data" ;;
        github) python3 "$tests/github_update_test.py" "$tree/github-update-test" ;;
        network) python3 "$tests/network_info_proxy_test.py" "$tree/core-regression-test" ;;
        desktop) # It runs with a scratch HOME, which toolbox must never see
            command -v mksquashfs > /dev/null || { echo "SKIP: needs mksquashfs"; return 77; }
            GIO_USE_VFS=local desktop-env-test ;;
        tls) python3 "$tests/tls_session_test.py" "$tree/tls-session-test" ;;
        names) # A private bus and runtime dir keep the real session untouched
            export XDG_RUNTIME_DIR=$tree/run
            mkdir -p -m 0700 "$XDG_RUNTIME_DIR"
            dbus-run-session -- sandbox-own-names-test ;;
        lifecycle)
            python3 "$tests/sandbox_lifecycle_test.py" "$tree/src/app-manager" \
                "$tree/sandbox-workflow-driver" ;;
        portal) python3 "$tests/sandbox_portal_test.py" "$tree/src/app-manager" ;;
        guard) # As a service: in an editor's terminal its app ends up in the editor's scope
            systemd-run --user --wait --pipe --quiet --collect -E PATH -E GSETTINGS_BACKEND \
                -E "APP_MANAGER_TEST_MKSQUASHFS=${APP_MANAGER_TEST_MKSQUASHFS:-mksquashfs}" \
                python3 "$tests/sandbox_suspend_guard_test.py" "$tree/src/app-manager" ;;
        *) echo "Unknown suite: $1"; false ;;
    esac
}

report() {
    local log=$1/${2//\//_}.log status=0
    suite "$2" > "$log" 2>&1 || status=$?
    if [ $status = 77 ]; then
        echo "SKIP $2 ($(tail -n 1 "$log"))"
    elif [ $status = 0 ]; then
        echo "ok   $2"
    else
        echo "FAIL $2 (exit $status, $log)"
        return 1
    fi
}
export -f suite report

[ $# -gt 0 ] || set -- $(GIO_USE_VFS=local core-regression-test -l) submission ui github network \
    desktop tls names lifecycle portal guard
others=() guard=()
for name; do
    if [ "$name" = guard ]; then guard=(guard); else others+=("$name"); fi
done
failed=0
if [ ${#others[@]} -gt 0 ]; then
    printf '%s\n' "${others[@]}" | xargs -P "$(nproc)" -I{} bash -c 'report "$@"' _ "$logs" {} ||
        failed=1
fi
# It freezes and thaws whole scopes, so nothing may run beside it
if [ ${#guard[@]} -gt 0 ]; then report "$logs" guard || failed=1; fi
exit $failed
