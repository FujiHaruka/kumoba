#!/usr/bin/env bash
# Called by .github/workflows/release-pr.yml on every push to main: keeps one pull request,
# "Release vX.Y.Z" from the branch release/next, holding the release commit of
# scripts/prepare-release.sh on top of main, with the release notes and the pull requests
# merged since the last release in its body. Merging it releases. The version comes from
# scripts/next-version.sh, or from the argument, and a version picked by hand stays until
# the release or until the pull request is closed. With an empty Unreleased section it
# closes the pull request, and
# while the merged release is still running it waits for that run to call it again. Then it
# starts .github/workflows/ci.yml on the branch, since pushes made with the workflow's token
# start no workflows. --dry-run prints the pull request and leaves the checkout as it was.
#   scripts/release-pr.sh [--dry-run] [version]
set -euo pipefail
cd "$(dirname "$0")/.."
branch=release/next
dry_run=false
if [[ "${1:-}" == --dry-run ]]; then dry_run=true; shift; fi
requested=${1:-}
pinned='The version was picked by hand. Close this pull request to go back to the version the changelog gives.'
newer() { [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" == "$1" ]]; }
write() { if [[ "$dry_run" == true ]]; then printf 'dry run, skipped: %s\n' "$*"; else "$@"; fi; }

current=$(bash scripts/version.sh)
lookup=0
git ls-remote --exit-code --tags origin "refs/tags/v$current" >/dev/null || lookup=$?
if (( lookup == 2 )); then
  echo "v$current is not tagged yet: its release is still running and calls this again when it finishes"
  exit 0
fi
(( lookup == 0 )) || { echo "could not look up the tag v$current" >&2; exit "$lookup"; }
open_pr=$(gh pr list --head "$branch" --base main --state open --json number --jq '.[0].number // empty')
status=0
next=$(bash scripts/next-version.sh) || status=$?
if (( status == 3 )); then
  [[ -z "$open_pr" ]] || write gh pr close "$open_pr"
  exit 0
fi
(( status == 0 )) || exit "$status"
if [[ -z "$requested" && -n "$open_pr" ]]; then
  requested=$(gh pr view "$open_pr" --json title,body --jq "select(.body | contains(\"$pinned\")) | .title" | sed -n 's/^Release v//p')
fi
version=${requested:-$next}
newer "$version" "$current" || { echo "v$version is not newer than the released v$current" >&2; exit 2; }

[[ -z "$(git status --porcelain)" ]] || { echo 'working tree must be clean' >&2; exit 2; }
base=$(git rev-parse HEAD)
body=$(mktemp)
cleanup() { rm -f "$body"; if [[ "$dry_run" == true ]]; then git reset --quiet --hard "$base"; fi; }
trap cleanup EXIT
since=$(git log -1 --format=%cI "v$current")
prs=$(gh pr list --base main --state merged --search "merged:>=$since" --limit 500 --json number,title,mergeCommit \
  --jq '.[] | [.mergeCommit.oid, "- #\(.number) \(.title)"] | @tsv' |
  awk -F '\t' 'NR == FNR { ours[$1] = 1; next } ($1 in ours) { print $2 }' <(git rev-list "v$current..$base") - | sort -t '#' -k 2 -n)
bash scripts/prepare-release.sh "$version"
git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
  commit --quiet -m "Release v$version"

{
  printf 'Merging this releases v%s: `.github/workflows/release.yml` builds, smoke tests and publishes it, then tags the merge commit. To release another version, run the release-pr workflow with that version. When a change touches macOS sandboxes or the macOS live view, run the macOS checks in docs/releasing.md first.\n\n' "$version"
  [[ -z "$requested" ]] || printf '%s\n\n' "$pinned"
  printf '## Pull requests\n\n%s\n\n' "${prs:-None found.}"
  printf '## Release notes\n\n'
  bash scripts/release-notes.sh "$version"
} | awk -v max=60000 'cut { next } { size += length($0) + 1 } size > max { print "\nThe notes go on in CHANGELOG.md on this branch."; cut = 1; next } { print }' > "$body"

if [[ "$dry_run" == true ]]; then
  printf '\n--- title: Release v%s (branch %s, commit %s)\n' "$version" "$branch" "$(git rev-parse --short HEAD)"
  git show --stat --format='%an <%ae>%n%s' HEAD | cat
  printf -- '--- body:\n'
  cat "$body"
fi
if ! write git push --quiet --force origin "HEAD:refs/heads/$branch"; then
  echo "pushing $branch was refused; recreating it, which closes its open pull request" >&2
  git push --quiet origin --delete "$branch"
  git push --quiet origin "HEAD:refs/heads/$branch"
  open_pr=
fi
if [[ -n "$open_pr" ]]; then
  write gh pr edit "$open_pr" --title "Release v$version" --body-file "$body"
else
  write gh pr create --base main --head "$branch" --title "Release v$version" --body-file "$body"
fi
write gh workflow run ci.yml --ref "$branch"
