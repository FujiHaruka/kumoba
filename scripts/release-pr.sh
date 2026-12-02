#!/usr/bin/env bash
# Called by .github/workflows/release-pr.yml on every push to main to keep one pull request,
# "Release vX.Y.Z" from the branch release/next, holding the release commit of
# scripts/prepare-release.sh on top of main. Merging it releases. Each step runs in its own
# job so that cargo and npm, which run dependency code, never run with a write token.
#   plan [version]      read token: prints action=, pr=, version= and picked= lines. skip
#                       while the last version is untagged (its release is running and
#                       calls start when done), close when Unreleased is empty, else build.
#                       A version picked by hand stays until the release or until the pull
#                       request is closed.
#   build <version> <bundle>
#                       no token: commits the release on HEAD and writes it as a git bundle.
#   publish <version> <bundle> <pr> <picked>
#                       write token, runs no cargo or npm: checks that the bundle holds one
#                       commit on top of HEAD changing only the release files, force-pushes it
#                       to release/next, creates or updates the pull request, and starts
#                       ci.yml on the branch, since pushes made with the workflow's token start
#                       no workflows.
#   close <pr>          closes the release pull request.
#   start               starts release-pr.yml on main; called by release.yml after a release.
#   --dry-run [version] runs plan, build and publish here with DRY_RUN=true, which skips
#                       every push and GitHub change, and leaves the checkout as it was.
set -euo pipefail
cd "$(dirname "$0")/.."
branch=release/next
bot=app/github-actions
picked_note='The version was picked by hand. Close this pull request to go back to the version the changelog gives.'
bot_git=(-c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com')
newer() { [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" == "$1" ]]; }
write() { if [[ "${DRY_RUN:-false}" == true ]]; then printf 'dry run, skipped: %s\n' "$*"; else "$@"; fi; }
clean() { [[ -z "$(git status --porcelain)" ]] || { echo 'working tree must be clean' >&2; exit 2; }; }
release_pr() {
  gh pr list --head "$branch" --base main --state open --json number,isCrossRepository,author \
    --jq "[.[] | select((.isCrossRepository | not) and .author.login == \"$bot\")][0].number // empty"
}

plan() {
  local requested=${1:-} current lookup=0 pr status=0 next picked=false version
  if [[ -n "$requested" && ! "$requested" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "the release pull request takes X.Y.Z versions, not $requested; release a prerelease with scripts/release.sh" >&2
    exit 2
  fi
  current=$(bash scripts/version.sh)
  git ls-remote --exit-code --tags origin "refs/tags/v$current" >/dev/null || lookup=$?
  if (( lookup == 2 )); then
    echo "v$current is not tagged: its release is running, or the merge did not release (see its release run)" >&2
    printf 'action=skip\n'
    return
  fi
  (( lookup == 0 )) || { echo "could not look up the tag v$current" >&2; exit "$lookup"; }
  pr=$(release_pr)
  next=$(bash scripts/next-version.sh) || status=$?
  if (( status == 3 )); then
    printf 'action=close\npr=%s\n' "$pr"
    return
  fi
  (( status == 0 )) || exit "$status"
  if [[ -z "$requested" && -n "$pr" ]]; then
    requested=$(gh pr view "$pr" --json title,body --jq "select(.body | contains(\"$picked_note\")) | .title" | sed -n 's/^Release v//p')
  fi
  [[ -z "$requested" ]] || picked=true
  version=${requested:-$next}
  newer "$version" "$current" || { echo "v$version is not newer than the released v$current" >&2; exit 2; }
  printf 'action=build\npr=%s\nversion=%s\npicked=%s\n' "$pr" "$version" "$picked"
}

build() {
  local version=${1:?} bundle=${2:?} base
  clean
  base=$(git rev-parse HEAD)
  bash scripts/prepare-release.sh "$version"
  git "${bot_git[@]}" commit --quiet -m "Release v$version"
  git bundle create "$bundle" "$base..HEAD"
}

publish() {
  local version=${1:?} bundle=${2:?} pr=${3:-} picked=${4:-false} base commit last prs body extra
  clean
  base=$(git rev-parse HEAD)
  git bundle verify --quiet "$bundle"
  git fetch --quiet "$bundle" HEAD
  commit=$(git rev-parse FETCH_HEAD)
  [[ "$(git rev-list --count "$base..$commit")" == 1 && "$(git rev-parse "$commit^")" == "$base" ]] ||
    { echo "the bundle must hold one commit on top of $base" >&2; exit 1; }
  [[ "$(git log -1 --format=%s "$commit")" == "Release v$version" ]] || { echo "the bundled commit is not \"Release v$version\"" >&2; exit 1; }
  [[ "$(bash scripts/version.sh "$commit")" == "$version" ]] || { echo "the bundled commit does not set version $version" >&2; exit 1; }
  extra=$(comm -23 <(git diff --name-only "$base" "$commit" | sort) <(bash scripts/prepare-release.sh --files | sort))
  [[ -z "$extra" ]] || { printf 'the bundled commit changes files a release does not: %s\n' "$extra" >&2; exit 1; }

  last=$(git describe --tags --abbrev=0 --match 'v*' "$base")
  prs=$(gh pr list --base main --state merged --search "merged:>=$(git log -1 --format=%cI "$last")" --limit 500 --json number,title,mergeCommit \
    --jq '.[] | [.mergeCommit.oid, "- #\(.number) \(.title | gsub("(?<m>@[A-Za-z0-9][A-Za-z0-9/_-]*)"; "`\(.m)`"))"] | @tsv' |
    awk -F '\t' 'NR == FNR { ours[$1] = 1; next } ($1 in ours) { print $2 }' <(git rev-list "$last..$base") - | sort -t '#' -k 2 -n)
  body=$(mktemp)
  git checkout --quiet "$commit" -- CHANGELOG.md
  {
    printf 'Merging this releases v%s: `.github/workflows/release.yml` builds, smoke tests and publishes it, then tags the merge commit. To release another version, run the release-pr workflow with that version. When a change touches macOS sandboxes or the macOS live view, run the macOS checks in docs/releasing.md first.\n\n' "$version"
    [[ "$picked" != true ]] || printf '%s\n\n' "$picked_note"
    printf '## Pull requests\n\n%s\n\n' "${prs:-None found.}"
    printf '## Release notes\n\n'
    bash scripts/release-notes.sh "$version"
  } | awk -v max=60000 'cut { next } { size += length($0) + 1 } size > max { print "\nThe notes go on in CHANGELOG.md on this branch."; cut = 1; next } { print }' > "$body"
  git checkout --quiet HEAD -- CHANGELOG.md

  if [[ "${DRY_RUN:-false}" == true ]]; then
    printf -- '--- title: Release v%s (branch %s, commit %s)\n' "$version" "$branch" "$(git rev-parse --short "$commit")"
    git show --stat --format='%an <%ae>%n%s' "$commit" | cat
    printf -- '--- body:\n'
    cat "$body"
  fi
  if ! write git push --quiet --force origin "$commit:refs/heads/$branch"; then
    echo "pushing $branch was refused. When the error says the workflow's token may not create or update workflow files, a change under .github/workflows reached main since $branch was last pushed: delete the branch $branch by hand, which closes its pull request, and run the release-pr workflow again." >&2
    rm -f "$body"
    exit 1
  fi
  if [[ -n "$pr" ]]; then
    write gh pr edit "$pr" --title "Release v$version" --body-file "$body"
  else
    write gh pr create --base main --head "$branch" --title "Release v$version" --body-file "$body"
  fi
  rm -f "$body"
  write gh workflow run ci.yml --ref "$branch"
}

dry_run() {
  local base work line action='' pr='' version='' picked=false
  export DRY_RUN=true
  clean
  base=$(git rev-parse HEAD)
  work=$(mktemp -d)
  trap 'git reset --quiet --hard "'"$base"'"; rm -rf "'"$work"'"' EXIT
  while IFS= read -r line; do
    case "$line" in
      action=*) action=${line#*=} ;;
      pr=*) pr=${line#*=} ;;
      version=*) version=${line#*=} ;;
      picked=*) picked=${line#*=} ;;
    esac
  done < <(plan "${1:-}")
  printf 'plan: action=%s pr=%s version=%s picked=%s\n' "$action" "$pr" "$version" "$picked"
  case "$action" in
    skip) return ;;
    close) [[ -z "$pr" ]] || write gh pr close "$pr"; return ;;
  esac
  build "$version" "$work/release.bundle"
  git reset --quiet --hard "$base"
  publish "$version" "$work/release.bundle" "$pr" "$picked"
}

command=${1:-}
shift || true
case "$command" in
  plan) plan "$@" ;;
  build) build "$@" ;;
  publish) publish "$@" ;;
  close) [[ -z "${1:-}" ]] || write gh pr close "$1" ;;
  start) write gh workflow run release-pr.yml --ref main ;;
  --dry-run) dry_run "$@" ;;
  *) echo 'usage: release-pr.sh plan [version] | build <version> <bundle> | publish <version> <bundle> <pr> <picked> | close <pr> | start | --dry-run [version]' >&2; exit 2 ;;
esac
