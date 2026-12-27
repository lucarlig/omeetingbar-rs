#!/usr/bin/env bash
# Builds the program, and puts the plugin on the Omarchy bar. Run it again after
# an update. It never calls sudo and leaves an existing config alone.
#
#   ./install.sh              build, install, enable
#   ./install.sh --uninstall  disable the plugin, remove what this script made
set -euo pipefail

id="io.github.lucarlig.omeetingbar"
original="io.github.disy-mk.omeetingbar"
config="$HOME/.config/omarchy/omeetingbar.json"
link="$HOME/.local/bin/omeetingbar"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/omeetingbar"
runtime="${XDG_RUNTIME_DIR:-/run/user/$UID}/omeetingbar"
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)

fail() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

plugin_enabled() {
  omarchy plugin list --json | jq -e --arg id "$1" 'any(.[]; .id == $id and .enabled)' >/dev/null
}

# Nothing there, or a link that this script made.
link_is_free() {
  [[ -L $link ]] || { [[ ! -e $link ]]; return; }
  [[ $(readlink -- "$link") == */"$id"/bin/omeetingbar ]]
}

[[ ${here##*/} == "$id" ]] || fail "clone the repository into ~/.config/omarchy/plugins/$id"

case "${1:-}" in
  --uninstall)
    omarchy plugin disable "$id"
    [[ -L $link && $(readlink -- "$link") == "$here"/* ]] && rm -- "$link"
    rm -rf -- "$runtime" "$cache"
    echo "Disabled. Your settings are still in $config."
    echo "To end the Google login: $here/bin/omeetingbar logout"
    echo "To delete the plugin:    omarchy plugin remove $id"
    exit 0
    ;;
  "") ;;
  *) fail "unknown option: $1" ;;
esac

# Everything that can say no comes before the first change.
command -v cargo >/dev/null || fail "Rust is missing. Install it with: omarchy pkg add rust"
plugin_enabled "$original" && fail "the original OMeetingBar is still on. Both use the same names, so switch it off first:
    omarchy plugin disable $original && ./install.sh"
link_is_free || fail "$link is not from this plugin. Move it away first."

# Built outside the plugin folder: the shell reloads the plugin whenever a file
# in here changes.
# The fixed address saves about 1.5 MB per run: a relocatable program rewrites its
# time zone tables at every start.
CARGO_TARGET_DIR="$cache/target" cargo rustc --release --locked --bin omeetingbar \
  --manifest-path "$here/Cargo.toml" -- -C relocation-model=static
mkdir -p "$here/bin"
install -m755 "$cache/target/release/omeetingbar" "$here/bin/omeetingbar.new"
mv -- "$here/bin/omeetingbar.new" "$here/bin/omeetingbar"

omarchy plugin validate "$here"
[[ -e $config ]] || install -Dm600 "$here/config.example.json" "$config"
mkdir -p "${link%/*}"
# Again, as the build took a while.
link_is_free || fail "$link is not from this plugin. Move it away first."
ln -sfn "$here/bin/omeetingbar" "$link"

omarchy-shell shell rescanPlugins
for _ in {1..50}; do
  omarchy plugin list --json | jq -e --arg id "$id" 'any(.[]; .id == $id)' >/dev/null && break
  sleep 0.2
done
plugin_enabled "$id" || omarchy plugin enable "$id"
plugin_enabled "$id" || omarchy bar put "$id"

echo
echo "Installed. Next:"
echo "  omarchy restart shell                 after an update, to run the new version"
echo "  omeetingbar login --client FILE       sign in with Google (README.md, \"Google login\")"
echo "  omarchy-shell omeetingbar test        see the alert now"
echo "  omeetingbar fetch --diagnose          see what works and what does not"
