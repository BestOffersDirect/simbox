#!/usr/bin/env bash
# Run outside the checkout with a new tool environment on each native runner.
set -euo pipefail
root=$PWD
dist=$(cd "${1:?distribution directory required}" && pwd)
version=$(python -c 'import tomllib; print(tomllib.load(open("pyproject.toml", "rb"))["project"]["version"])')
case ${2:?expected local or pypi} in
  local) set -- --no-index --find-links "$dist" ;;
  pypi)
    test "v$version" = "$GITHUB_REF_NAME"
    set -- --default-index https://pypi.org/simple
    ;;
  *) exit 2 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
export UV_TOOL_DIR="$PWD/tools" UV_TOOL_BIN_DIR="$PWD/bin" SIMBOX_HOME="$PWD/state"
uv tool install --no-config --no-cache --no-build --python "$(command -v python)" "$@" "simbox==$version"
exe="$UV_TOOL_BIN_DIR/simbox"

# The universal wheel also provides a simbox command. Require the executable
# from the platform wheel that passed the native build and smoke tests.
arch=$(uname -m)
case "$(uname -s)-$arch" in
  Linux-x86_64) platform=manylinux ;;
  Darwin-arm64|Darwin-x86_64) platform=macosx ;;
  *) exit 2 ;;
esac
shopt -s nullglob
wheels=("$dist/simbox-$version-py3-none-$platform"*_"$arch.whl")
test "${#wheels[@]}" = 1
echo "Checking ${wheels[0]##*/}"
unzip -p "${wheels[0]}" "simbox-$version.data/scripts/simbox" | cmp - "$exe"
test "$("$exe" --version)" = "simbox $version"
"$exe" acceptance --help >/dev/null
"$exe" verify --spec simbox.toml --help >/dev/null
"$exe" completion bash | bash -n
bash "$root/crates/simbox-cli/tests/release-e2e.sh" "$exe"
