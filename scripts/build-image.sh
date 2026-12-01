#!/usr/bin/env bash
# Called by hand, by scripts/ci-image.sh and by scripts/release-images.sh. Builds
# images/<name>/Dockerfile for the host's architecture, or adds the kumoba guest on top of an
# existing image with --from, and streams the filesystem into an ext4 disk at
# .local/images/<name>.raw. Needs Docker with buildx. DISK_SIZE sets the sparse disk size (default 16G).
#   scripts/build-image.sh [name]
#   scripts/build-image.sh --from <image> <name>
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/host-env.sh
usage='usage: build-image.sh [name] | build-image.sh --from <image> <name>'
from=""
if [[ "${1:-}" == --from ]]; then
  [[ $# -eq 3 && -n "$2" ]] || { echo "$usage" >&2; exit 2; }
  from=$2
  name=$3
else
  [[ $# -le 1 ]] || { echo "$usage" >&2; exit 2; }
  name=${1:-default}
fi
[[ "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || { echo "invalid image name: $name" >&2; exit 2; }
[[ -n "$from" || -f "images/$name/Dockerfile" ]] || { echo "no such image: images/$name" >&2; exit 2; }
case "$image_arch" in
  arm64) platform=linux/arm64 ;;
  x86_64) platform=linux/amd64 ;;
esac
bash scripts/build.sh
context=$(mktemp -d .local/image-context.XXXXXX)
trap 'rm -rf "$context" ".local/images/$name.raw.next"' EXIT
build_args=()
if [[ -n "$from" ]]; then
  mkdir "$context/rootfs"
  # Only the kumoba-* files of the default overlay: its other files, like /etc/pip.conf, would
  # replace the existing image's own configuration.
  (cd images/default/rootfs && find . -type f -name 'kumoba-*' -print0 | tar --null -T - -cf -) | tar -C "$context/rootfs" -xf -
  printf '%s\n' 'ARG BASE' 'FROM ${BASE}' \
    'COPY --chmod=0755 kumoba-guest kumoba-view /usr/local/bin/' 'COPY rootfs/ /' > "$context/Dockerfile"
  build_args=(--build-arg "BASE=$from")
else
  cp -R "images/$name/." "$context/"
fi
cp .local/bin/kumoba-guest .local/bin/kumoba-view "$context/"
docker build --platform "$platform" -t kumoba-image:mkfs images/mkfs
mkdir -p .local/images
rm -f ".local/images/$name.raw.next"
truncate -s "${DISK_SIZE:-16G}" ".local/images/$name.raw.next"
# BuildKit streams the final stage as a tar, so the image never enters Docker's image store,
# where dockerd would hold and re-export every layer of a multi-GB image.
# mkfs.ext4 -d reads the tar through libarchive, which needs a UTF-8 locale for non-ASCII file names.
docker buildx build --platform "$platform" --provenance=false --sbom=false ${build_args[@]+"${build_args[@]}"} --output type=tar,dest=- "$context" \
  | docker run --rm -i --platform "$platform" -e LC_ALL=C.UTF-8 -v "$PWD/.local/images:/out" kumoba-image:mkfs \
    mkfs.ext4 -q -F -b 4096 -E root_owner=0:0 -d - "/out/$name.raw.next"
mv ".local/images/$name.raw.next" ".local/images/$name.raw"
printf '%s\n' "$PWD/.local/images/$name.raw"
