#!/bin/sh
# A stand-in for the real gh in the passthrough tests (selected with GH_LIVE_REAL_GH, GH_PATH or PATH).
# It echoes its argv and the recursion marker, writes one line to stderr, and exits with $FAKE_GH_EXIT (default 0).
# `gh auth token` answers $FAKE_GH_TOKEN (exit 1 when unset) so token lookup can be tested without a real login.
if [ "$1" = "auth" ] && [ "$2" = "token" ]; then
  if [ -n "$FAKE_GH_TOKEN" ]; then printf '%s\n' "$FAKE_GH_TOKEN"; exit 0; fi
  exit 1
fi
printf 'fake-gh argc=%s\n' "$#"
for a in "$@"; do printf 'arg=%s\n' "$a"; done
printf 'active=%s\n' "${GH_LIVE_ACTIVE-unset}"
printf 'fake-gh-stderr\n' >&2
exit "${FAKE_GH_EXIT:-0}"
