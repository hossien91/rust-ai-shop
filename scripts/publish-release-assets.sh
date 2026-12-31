#!/usr/bin/env bash
# Publish bundle assets to a rolling GitHub release.
#
# `gh release upload --clobber` deletes every existing asset and immediately
# uploads its replacement. One transient GitHub 5xx halfway through leaves the
# release with a catalog that advertises files which were never uploaded, and
# devices get a 404 on `ui.zip`. Upload the package archives first and the
# catalogs last, removing each old asset explicitly and retrying every request
# with backoff.
set -euo pipefail

tag=${1:?usage: publish-release-assets.sh <tag> <directory>}
dir=${2:?usage: publish-release-assets.sh <tag> <directory>}
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be set}

release_id() {
  gh api "repos/$repo/releases/tags/$tag" --jq .id
}

delete_existing_asset() {
  local name=$1 attempt ids id rid
  for attempt in 1 2 3 4 5; do
    if ! rid=$(release_id 2>/dev/null); then
      echo "release lookup failed for $tag (attempt $attempt)" >&2
      sleep $((attempt * 3))
      continue
    fi
    ids=$(gh api --paginate "repos/$repo/releases/$rid/assets?per_page=100" \
      --jq ".[] | select(.name == \"$name\") | .id" 2>/dev/null || true)
    if [ -z "$ids" ]; then
      return 0
    fi
    for id in $ids; do
      gh api -X DELETE "repos/$repo/releases/assets/$id" >/dev/null 2>&1 || true
    done
    sleep $((attempt * 2))
  done
  echo "could not remove existing asset $name" >&2
  return 1
}

upload_asset() {
  local file=$1 name attempt
  name=$(basename "$file")
  for attempt in 1 2 3 4 5 6; do
    if delete_existing_asset "$name"; then
      if gh release upload "$tag" "$file" --repo "$repo"; then
        echo "published $name"
        return 0
      fi
    fi
    echo "upload of $name failed (attempt $attempt); retrying" >&2
    sleep $((attempt * 5))
  done
  echo "giving up on $name" >&2
  return 1
}

shopt -s nullglob
zips=("$dir"/*.zip)
if [ ${#zips[@]} -eq 0 ]; then
  echo "no package archives in $dir" >&2
  exit 1
fi

for file in "${zips[@]}"; do
  upload_asset "$file"
done

# The catalogs go last: until every archive above is in place, the previously
# published catalogs remain usable and no device is offered a missing bundle.
for catalog in "$dir/catalog.json" "$dir/catalog-v2.json"; do
  if [ ! -f "$catalog" ]; then
    echo "missing catalog $catalog" >&2
    exit 1
  fi
  upload_asset "$catalog"
done
