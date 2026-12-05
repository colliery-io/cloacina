#!/usr/bin/env bash
# CLOACINA-T-1374: removes from a `target` folder what must not be in a
# prebuilt image.
#
# Usage: ci/images/prune.sh <target folder> <skeleton folder>
#
#   - The output of the crates of this repository. The image was built from
#     empty source files. cargo compares the time of a source file with the
#     time of the output: a real source file that is older than the image
#     would give the empty crate. With no output, cargo compiles the crate.
#     cargo 1.100 keeps the output of a package in
#     <target>/<profile>/build/<package>/.
#   - The object files that a build script made from C and C++ sources. The
#     static library next to them is what the crate links.
#   - The incremental folders and the files that cargo copies to the top of
#     a profile folder.
set -euo pipefail

target=${1:?target folder}
skeleton=${2:?skeleton folder}

mapfile -t packages < <(
  find "$skeleton" -name Cargo.toml -not -path '*/target/*' -print0 \
    | xargs -0 awk '
        FNR == 1 { in_package = 0 }
        /^\[/ { in_package = ($0 == "[package]") }
        in_package && /^name[[:space:]]*=/ {
          gsub(/^name[[:space:]]*=[[:space:]]*"|".*$/, ""); print
        }' \
    | sort -u
)
if [ "${#packages[@]}" -eq 0 ]; then
  echo "prune.sh: no package in $skeleton" >&2
  exit 1
fi

# <target>/<profile>/build and <target>/<triple>/<profile>/build.
while IFS= read -r -d '' build; do
  for package in "${packages[@]}"; do
    rm -rf "${build:?}/${package}"
  done
  profile=$(dirname "$build")
  rm -rf "$profile/incremental" "$profile/examples"
  find "$profile" -maxdepth 1 -type f -delete
done < <(find "$target" -mindepth 2 -maxdepth 3 -type d -name build -print0)

find "$target" -type f -name '*.o' ! -name '*.rcgu.o' -path '*/out/*' -delete

echo "prune.sh: removed the output of ${#packages[@]} packages of this repository"
du -sh "$target"
