#!/usr/bin/env bash
# CLOACINA-T-1374: makes a files-only image from the `target` folders of a
# skeleton build, and pushes it.
#
# Usage: ci/images/push-data.sh <name> <reference> <skeleton folder> <checkout>
#
# It moves each `target` folder of the skeleton into the build context, with
# its path, and the crates that cargo downloaded (~/.cargo/registry/index,
# ~/.cargo/registry/cache, ~/.cargo/git/db). Then it builds
# ci/images/<name>/Dockerfile and pushes it. The layers use zstd.
set -euo pipefail

name=${1:?name}
reference=${2:?reference}
skeleton=${3:?skeleton folder}
checkout=${4:?checkout}
context=${RUNNER_TEMP:?}/ci-image-${name}

rm -rf "$context"
mkdir -p "$context/workspace" "$context/cargo/registry" "$context/cargo/git"

while IFS= read -r -d '' target; do
  "$checkout/ci/images/prune.sh" "$target" "$skeleton"
  relative=${target#"$skeleton"/}
  mkdir -p "$context/workspace/$(dirname "$relative")"
  mv "$target" "$context/workspace/$relative"
done < <(find "$skeleton" -type d -name target -prune -print0)

cargo_home=${CARGO_HOME:-$HOME/.cargo}
for part in registry/index registry/cache git/db; do
  if [ -d "$cargo_home/$part" ]; then
    cp -a "$cargo_home/$part" "$context/cargo/$part"
  fi
done

cp "$checkout/ci/images/$name/Dockerfile" "$context/Dockerfile"
echo "content of the image:"
du -sh "$context"/workspace "$context"/cargo
find "$context/workspace" -maxdepth 4 -type d -name target -exec du -sh {} +

docker buildx build "$context" \
  --file "$context/Dockerfile" \
  --label "org.opencontainers.image.source=https://github.com/${GITHUB_REPOSITORY:-colliery-io/cloacina}" \
  --label "org.opencontainers.image.description=Prebuilt CI image ${name} of cloacina (not a release)" \
  --provenance=false \
  --output "type=image,name=${reference},push=true,compression=zstd,compression-level=3,force-compression=true,oci-mediatypes=true"

docker buildx imagetools inspect "$reference"
