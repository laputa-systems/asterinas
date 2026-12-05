#!/bin/sh
# extract.sh LABEL LOGFILE... -- dump per-check records as TSV: label binary name status detail
set -u
LABEL=$1; shift
for log in "$@"; do
  awk -v g="$LABEL" 