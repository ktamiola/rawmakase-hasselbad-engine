#!/bin/sh
# Packages the extension: the program, plus the baked film assets at
# assets/film inside the package (the window and the installer read them
# beside the program). Run from the repository root or this folder.
set -eu
cd "$(dirname "$0")"

# The baked assets, copied in so the package is self-contained.
rm -rf assets/film
mkdir -p assets
cp -R ../assets/film assets/film

# Build the program, then include every asset file at its path (paths
# carry spaces, so the arguments are built as a list).
cargo build --release -p hb-rawmakase-ext
set --
while IFS= read -r f; do
    set -- "$@" --include "$f"
done <<EOF
$(find assets/film -type f)
EOF
cargo rawmakase package --program ../target/release/hb-engine-ext "$@"
ls -la target/rmext/
