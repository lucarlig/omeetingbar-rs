#!/usr/bin/env bash
# Downloads the program, and puts the plugin on the Omarchy bar. Run it again after
# an update. It never calls sudo and leaves an existing config alone.
#
#   ./install.sh              download, install, enable
#   ./install.sh --build      the same, but build the program here, with Rust
#   ./install.sh --program    only download the program; the button in the bar does this
#   ./install.sh --uninstall  disable the plugin, remove what this script made
set -euo pipefail

id="io.github.lucarlig.omeetingbar"
original="io.github.disy-mk.omeetingbar"
config="$HOME/.config/omarchy/omeetingbar.json"
link="$HOME/.local/bin/omeetingbar"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/omeetingbar"
runtime="${XDG_RUNTIME_DIR:-/run/user/$UID}/omeetingbar"
mode=${1:-}
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)

fail() {
  printf 'install.sh: %s\n' "$*" >&2
  [[ $mode != --program ]] || omarchy-notification-send --app-name OMeetingBar -u normal "OMeetingBar" "$*"
  exit 1
}

plugin_enabled() {
  local answer
  answer=$(omarchy plugin list --json | jq --arg id "$1" 'any(.[]; .id == $id and .enabled)') &&
    [[ -n $answer ]] || fail "cannot read Omarchy's list of plugins"
  [[ $answer == true ]]
}

# Nothing there, or a link that this script made.
link_is_free() {
  [[ -L $link ]] || { [[ ! -e $link ]]; return; }
  [[ $(readlink -- "$link") == */"$id"/bin/omeetingbar ]]
}

# The program that GitHub built from the source of this version. Files of a release
# can be replaced, so only one with the checksum in this repository is installed.
download() {
  local version file
  version=$(jq -r .version "$here/manifest.json")
  file=omeetingbar-$(uname -m)
  files=$(mktemp -d)
  trap 'rm -rf -- "$files"' EXIT
  curl -fsSL --proto '=https' --output "$files/$file" \
    "https://github.com/lucarlig/omeetingbar-rs/releases/download/v$version/$file" ||
    fail "cannot download version $version for $(uname -m). To build it here instead: ./install.sh --build"
  (cd "$files" && sha256sum --check --strict --quiet --ignore-missing "$here/program.sha256") ||
    fail "the download does not have the checksum in program.sha256, so it was not installed"
  install -Dm755 "$files/$file" "$here/bin/omeetingbar.new"
  mv -- "$here/bin/omeetingbar.new" "$here/bin/omeetingbar"
}

# What the program needs around it. The version tells the bar that it is there.
finish() {
  [[ -e $config ]] || install -Dm600 "$here/config.example.json" "$config"
  mkdir -p "${link%/*}"
  ! link_is_free || ln -sfn "$here/bin/omeetingbar" "$link"
  jq -r .version "$here/manifest.json" >"$here/bin/version"
}

[[ ${here##*/} == "$id" ]] || fail "clone the repository into ~/.config/omarchy/plugins/$id"

case "$mode" in
  --uninstall)
    omarchy plugin disable "$id"
    [[ -L $link && $(readlink -- "$link") == "$here"/* ]] && rm -- "$link"
    rm -rf -- "$runtime" "$cache"
    echo "Disabled. Your settings are still in $config."
    echo "To end the Google login: $here/bin/omeetingbar logout"
    echo "To delete the plugin:    omarchy plugin remove $id"
    exit 0
    ;;
  "" | --build | --program) ;;
  *) fail "unknown option: $mode" ;;
esac

# Everything that can say no comes before the first change.
[[ $mode != --build ]] || command -v cargo >/dev/null || fail "Rust is missing"
# Both variants use the same files. Short, for a notification shows two lines.
plugin_enabled "$original" && fail "the original is still on. Run: omarchy plugin disable $original"
[[ $mode == --program ]] || link_is_free || fail "$link is not from this plugin. Move it away first."

if [[ $mode != --build ]]; then
  download
else
  # Built outside the plugin folder: the shell reloads the plugin whenever a file
  # in here changes.
  cargo build --release --locked --manifest-path "$here/Cargo.toml" --target-dir "$cache/target"
  install -Dm755 "$cache/target/release/omeetingbar" "$here/bin/omeetingbar.new"
  mv -- "$here/bin/omeetingbar.new" "$here/bin/omeetingbar"
fi

[[ $mode == --program ]] || omarchy plugin validate "$here"
finish
[[ $mode != --program ]] || exit 0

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
