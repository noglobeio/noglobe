#!/bin/bash
# The page of the image on Docker Hub: docs/docker-hub.md, the short description and the
# category. Needs DOCKERHUB_USERNAME and DOCKERHUB_TOKEN (read, write and delete).
set -euo pipefail
api=https://hub.docker.com/v2 image=noglobe/noglobe
short='S3-compatible object storage server with web console. Self-hosted, single node or cluster, in Rust.'
call() { # METHOD PATH, the body on stdin; secrets never become arguments
  curl -fsS --retry 3 -X "$1" -H 'Content-Type: application/json' -H @<(echo "${auth:-X-None: 1}") --data-binary @- "$api/$2"
}
jwt=$(jq -n '{username: env.DOCKERHUB_USERNAME, password: env.DOCKERHUB_TOKEN}' | call POST users/login | jq -r .token)
echo "::add-mask::$jwt"
auth="Authorization: Bearer $jwt"
jq -n --arg short "$short" --rawfile text docs/docker-hub.md '{description: $short, full_description: $text}' |
  call PATCH "repositories/$image/" > /dev/null
echo '[{"slug": "databases-and-storage", "name": "Databases & Storage"}]' | call PATCH "repositories/$image/categories" > /dev/null
curl -fsS "$api/repositories/$image/" | jq -j .full_description | cmp - docs/docker-hub.md
echo "Docker Hub shows docs/docker-hub.md"
