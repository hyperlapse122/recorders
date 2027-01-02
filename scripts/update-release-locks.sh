#!/usr/bin/env bash
# release-plz updates only the root Cargo.lock. This updates the lock files of the
# other workspaces that use the crates, and commits them to the release branch.
# The commit goes through GitHub's API, so that GitHub signs it and the App is its
# author: release-plz closes a release pull request with commits of people.
# Usage: GH_TOKEN=… GITHUB_REPOSITORY=owner/name update-release-locks.sh <branch>
set -euo pipefail
cd "$(dirname "$0")/.."
branch=$1
locks=(examples/bindings/Cargo.lock testing/app/Cargo.lock)

git fetch --quiet origin "$branch"
git checkout --quiet --detach FETCH_HEAD
for lock in "${locks[@]}"; do
  # Only the crates of this repository, and what they need now.
  cargo update --workspace --manifest-path "${lock%.lock}.toml"
done
if git diff --quiet -- "${locks[@]}"; then
  echo "The lock files are up to date."
  exit 0
fi

additions='[]'
for lock in "${locks[@]}"; do
  additions=$(jq --arg path "$lock" --rawfile text "$lock" \
    '. + [{path: $path, contents: ($text | @base64)}]' <<<"$additions")
done
# The API refuses the commit when the branch has moved.
# The files go through stdin: Linux limits an argument to 128 KiB.
jq --arg repository "$GITHUB_REPOSITORY" --arg branch "$branch" \
  --arg head "$(git rev-parse HEAD)" '{
    query: "mutation($input: CreateCommitOnBranchInput!) { createCommitOnBranch(input: $input) { commit { url } } }",
    variables: { input: {
      branch: { repositoryNameWithOwner: $repository, branchName: $branch },
      message: { headline: "chore: update the lock files of the examples and tests" },
      expectedHeadOid: $head,
      fileChanges: { additions: . }
    } }
  }' <<<"$additions" | gh api graphql --input - --jq .data.createCommitOnBranch.commit.url
