#!/bin/sh
# review.sh TASK: has the scene's sous-chef review a finished cook's branch
# and record its review (kitchn land TASK --reviewed), as only the sous-chef
# may, from its own pane; then waits until the review is recorded. The land
# scene runs it in setup, so Dana can land the cook on camera. Runs with
# the scene's environment (REX_SERVER, KR_HOME) on its scratch server.
set -eu
task=$1
state=$(kitchn status --json "$task" | python3 -c 'import json, sys; print(json.load(sys.stdin)[0]["state"])')
if [ "$state" != done ]; then
  echo "review.sh: $task is $state, not done: nothing to review" >&2
  exit 1
fi
block=$(rex --autostart=false block ls -s acme-storefront --json |
  python3 -c 'import json, sys; print(next(b["block_id"] for b in json.load(sys.stdin)["blocks"] if b["label"] == "shell"))')
say='The cook '"$task"' has finished. Review its branch and record your review with kitchn land --reviewed. Do not land it: Dana runs kitchn land. Reply in English.'
rex --autostart=false block call -b "$block" write "$(python3 -c 'import json, sys; print(json.dumps({"data": sys.argv[1]}))' "$say")" >/dev/null
sleep 2
rex --autostart=false block call -b "$block" write '{"data": "\r"}' >/dev/null
tries=0
until grep -q '"reviewed_head"' "$KR_HOME/tasks/$task/meta.json" 2>/dev/null; do
  tries=$((tries + 1))
  if [ "$tries" -gt 180 ] || [ ! -d "$KR_HOME" ]; then
    echo "review.sh: no review of $task recorded after 15 minutes" >&2
    exit 1
  fi
  sleep 5
done
