#!/usr/bin/env bash
# Bind Ctrl+Alt+Delete to Task Manager on GNOME, reversibly.
#
#   packaging/shortcut.sh install   take over Ctrl+Alt+Delete (GNOME's default is the "log out" dialog)
#   packaging/shortcut.sh remove    undo it and give the key back to "log out"
#   packaging/shortcut.sh status
#
# Install saves the previous "log out" binding in ~/.config/task-man/logout-binding.backup,
# so remove can restore exactly what you had. Pressing the shortcut again while Task Manager
# is already open just brings its window to the front.
set -euo pipefail

SCHEMA=org.gnome.settings-daemon.plugins.media-keys
SLOT_PATH=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/task-manager/
SLOT_SCHEMA="$SCHEMA.custom-keybinding:$SLOT_PATH"
COMBO='<Control><Alt>Delete'
BACKUP="${XDG_CONFIG_HOME:-$HOME/.config}/task-man/logout-binding.backup"
# Absolute path: the settings daemon does not use your shell's PATH.
CMD=${TASKMAN_CMD:-$(command -v task-man || true)}

have() { command -v gsettings >/dev/null || { echo "gsettings not found: this script is for GNOME." >&2; exit 1; }; }

# Print a gsettings string-array with $2 removed (when $1=remove) or appended (when $1=add).
edit_list() { # edit_list add|remove value  (list on stdin)
  python3 -c '
import ast, sys
op, value = sys.argv[1], sys.argv[2]
raw = sys.stdin.read().strip()
items = [] if raw.startswith("@as") else ast.literal_eval(raw)
items = [i for i in items if i != value]
if op == "add": items.append(value)
print("[" + ", ".join("\x27" + i + "\x27" for i in items) + "]")
' "$1" "$2"
}

status() {
  echo "log out binding : $(gsettings get $SCHEMA logout)"
  echo "custom bindings : $(gsettings get $SCHEMA custom-keybindings)"
  if gsettings list-keys "$SLOT_SCHEMA" >/dev/null 2>&1; then
    echo "task manager    : $(gsettings get "$SLOT_SCHEMA" binding)  ->  $(gsettings get "$SLOT_SCHEMA" command)"
  fi
}

case "${1:-status}" in
  install)
    have
    [ -n "$CMD" ] && [ -x "$CMD" ] || { echo "task-man not found; run 'make install PREFIX=\$HOME/.local' first (or set TASKMAN_CMD)." >&2; exit 1; }
    logout=$(gsettings get $SCHEMA logout)
    if [[ "$logout" == *"$COMBO"* ]]; then
      mkdir -p "$(dirname "$BACKUP")"
      [ -e "$BACKUP" ] || echo "$logout" > "$BACKUP"     # keep the *original*, even if run twice
      gsettings set $SCHEMA logout "$(echo "$logout" | edit_list remove "$COMBO")"
    fi
    gsettings set $SCHEMA custom-keybindings "$(gsettings get $SCHEMA custom-keybindings | edit_list add "$SLOT_PATH")"
    gsettings set "$SLOT_SCHEMA" name 'Task Manager'
    gsettings set "$SLOT_SCHEMA" command "$CMD"
    gsettings set "$SLOT_SCHEMA" binding "$COMBO"
    echo "Ctrl+Alt+Delete now launches: $CMD"
    status
    ;;
  remove)
    have
    gsettings set $SCHEMA custom-keybindings "$(gsettings get $SCHEMA custom-keybindings | edit_list remove "$SLOT_PATH")"
    gsettings reset-recursively "$SLOT_SCHEMA" 2>/dev/null || true
    if [ -e "$BACKUP" ]; then
      gsettings set $SCHEMA logout "$(cat "$BACKUP")"
      mv "$BACKUP" "$BACKUP.restored"
    else
      gsettings reset $SCHEMA logout
    fi
    echo "Ctrl+Alt+Delete restored to 'log out'."
    status
    ;;
  status) have; status ;;
  *) echo "usage: $0 install|remove|status" >&2; exit 2 ;;
esac
