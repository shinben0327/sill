#!/usr/bin/env bash
# Runs the tests that need a desktop against a private, headless GNOME Shell: its own session
# bus, a 1280x800 virtual monitor, nothing on your screen, your input untouched.
#
#   scripts/headless-test.sh            # cargo test -- --ignored, inside it
#   scripts/headless-test.sh CMD...     # any command inside it (WAYLAND_DISPLAY is set)
#
# The input test reads what reached a GTK window (scripts/input-probe.py) from the file in
# SILL_TEST_PROBE_LOG. Needs gnome-shell, dbus-run-session and python3-gi with GTK 4.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

if [[ "${SILL_HEADLESS_INSIDE:-}" != 1 ]]; then
  export SILL_HEADLESS_INSIDE=1
  # A bare session bus: nothing is started on demand, so the shell starts none of your session's
  # services (accounts, calendars, the keyring), and settings are the defaults (a US layout, no
  # extensions but ours), the same on every machine.
  bus=$(mktemp -d)
  cat >"$bus/session.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=$bus</listen>
  <auth>EXTERNAL</auth>
  <servicedir>$bus</servicedir>
  <policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy>
</busconfig>
CONF
  # Settings from a key file of our own: the defaults, but no "Welcome to GNOME" tour dialog,
  # which a fresh shell shows and which would take the focus, and our extension on.
  # This checkout's GNOME Shell extension (gnome-extension/), installed and enabled in the private
  # data and settings, so the window tests talk to the extension as it is here.
  mkdir -p "$bus/config/glib-2.0/settings" "$bus/data/gnome-shell/extensions"
  cp -r "$here/../gnome-extension/sill-linux@shinben0327.github.io" "$bus/data/gnome-shell/extensions/"
  cat >"$bus/config/glib-2.0/settings/keyfile" <<KEYS
[org/gnome/shell]
welcome-dialog-last-shown-version='9999'
enabled-extensions=['sill-linux@shinben0327.github.io']
disable-user-extensions=false
KEYS
  export GSETTINGS_BACKEND=keyfile XDG_CONFIG_HOME="$bus/config" XDG_DATA_HOME="$bus/data"
  dbus-run-session --config-file="$bus/session.conf" -- "$0" "$@"
  status=$?
  rm -rf "$bus"
  exit $status
fi

work=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; wait 2>/dev/null; rm -rf "$work"' EXIT
display=sill-headless-$$
gnome-shell --headless --wayland --no-x11 --virtual-monitor 1280x800 --wayland-display="$display" \
  >"$work/shell.log" 2>&1 &
shell=$!
# Ready once Mutter's screen cast answers and its Wayland socket is there (it comes later).
for _ in $(seq 1 200); do
  [[ -S "$XDG_RUNTIME_DIR/$display" ]] &&
    gdbus introspect --session -d org.gnome.Mutter.ScreenCast -o /org/gnome/Mutter/ScreenCast >/dev/null 2>&1 && break
  sleep 0.1
done
if [[ ! -S "$XDG_RUNTIME_DIR/$display" ]] || ! kill -0 "$shell" 2>/dev/null; then
  echo "the headless GNOME Shell did not come up; its log ends:" >&2
  tail -n 40 "$work/shell.log" >&2
  exit 1
fi
export WAYLAND_DISPLAY=$display
# GNOME 46 opens the overview when it starts, over every window; the tests begin at the desktop,
# as later GNOME starts headless. Asked through our extension, once it is on the bus.
for _ in $(seq 1 50); do
  gdbus call --session -d io.github.shinben0327.SillLinux.Shell -o /io/github/shinben0327/SillLinux/Shell \
    -m io.github.shinben0327.SillLinux.Shell1.Gesture swipeDown >/dev/null 2>&1 && break
  sleep 0.1
done

export SILL_TEST_PROBE_LOG="$work/probe.log" SILL_TEST_SHELL_LOG="$work/shell.log"
# No IBus on the bare bus: GTK's own input method (what GTK falls back to) handles Unicode entry.
GTK_IM_MODULE=gtk-im-context-simple GTK_A11Y=none python3 "$here/input-probe.py" 60 >"$SILL_TEST_PROBE_LOG" 2>"$work/probe.err" &
for _ in $(seq 1 100); do grep -q '^READY' "$SILL_TEST_PROBE_LOG" 2>/dev/null && break; sleep 0.1; done
grep -q '^READY' "$SILL_TEST_PROBE_LOG" || { echo "the probe window did not come up:" >&2; cat "$work/probe.err" >&2; exit 1; }

if [[ $# -eq 0 ]]; then
  # One at a time: the tests share the probe window, and one takes it out of full screen.
  cd "$here/.." && cargo test -- --ignored --test-threads=1
else
  "$@"
fi
