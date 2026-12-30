#!/bin/bash
# libraries.sh check|send: the client libraries in clients/ and their own repositories.
# check  would the version check of every library accept what is in clients/ now?
# send   opens a pull request into develop of each repository whose library changed (needs
#        GH_TOKEN). Merging develop into main there publishes the library.
set -uo pipefail
mode=$1 top=$PWD work=$(mktemp -d) bad=0
title=$(git log -1 --format=%s) sha=$(git rev-parse HEAD)
one() { # LIBRARY; stops at the first error
  set -e
  repo=noglobeio/noglobe-$1
  git clone -q --branch develop "https://github.com/$repo" "$work/$1"; cd "$work/$1"
  # By content: 0.4.0 and 0.5.0 have the same length, and both files may be of the same second.
  rsync -a --checksum --delete --exclude .git --exclude .github --exclude .gitignore "$top/clients/$1/" ./
  git add -A
  if git diff --cached --quiet; then echo "$1: the same"; return; fi
  git -c user.name=noglobe-sync -c user.email=noglobe-sync@users.noreply.github.com commit -qm "$title" -m "From noglobeio/noglobe@$sha"
  # The check of the library itself, so that both places agree.
  bash -c "$(yq '.jobs.version.steps[] | select(.id == "version") | .run' .github/workflows/publish.yml)"
  [ "$mode" = send ] || return 0
  git -c credential.helper= -c credential.helper="!f() { echo username=x-access-token; echo password=\$GH_TOKEN; }; f" push -q --force origin HEAD:refs/heads/sync
  if [ "$(gh pr list --repo "$repo" --head sync --base develop --state open --json number --jq length)" = 0 ]; then
    gh pr create --repo "$repo" --head sync --base develop --title "$title" \
      --body "Made in [noglobe](https://github.com/noglobeio/noglobe/tree/$sha/clients/$1). It is published when develop is merged into main."
  else echo "$1: the open pull request is updated"; fi
}
for library in clients/*/; do
  library=$(basename "$library")
  echo "::group::$library"; (one "$library")
  # $? is the subshell status; one() runs in a subshell so its cd and exit stay contained.
  # shellcheck disable=SC2181
  [ $? = 0 ] || { bad=1; echo "::error::$library: see above"; }
  echo "::endgroup::"
done
rm -rf "$work"; exit $bad
