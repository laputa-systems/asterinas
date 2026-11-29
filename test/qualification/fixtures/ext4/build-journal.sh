#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
set -eu

tools=$(nix-build --no-out-link test/qualification/adapter/e2fsprogs.nix)
directory=target/qualification/inputs/ext4
mkdir -p .work/tmp
scratch=$(mktemp -d .work/tmp/ext4-journal.XXXXXX)
trap 'rm -rf "$scratch"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
export E2FSPROGS_FAKE_TIME=0 SOURCE_DATE_EPOCH=0

for profile in v1 v3 v3-stream v3-revoke v3-torn-revoke v3-rewrite; do
    if [ "$profile" = v1 ]; then
        fixture="$directory/basic.ext4"
        marker=Pc14-basic
    else
        fixture="$directory/large-address.ext4"
        marker=Pc14-large-address
    fi
    "$tools/bin/e2fsck" -fn "$fixture"
    original_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$fixture")
    test -n "$original_marker"
    data_block=$("$tools/bin/debugfs" -R 'bmap /marker.txt 0' "$fixture")
    test "$data_block" -gt 0
    dd if="$fixture" of="$scratch/payload" bs=4096 skip="$data_block" count=1
    printf P | dd of="$scratch/payload" conv=notrunc
    cp "$fixture" "$scratch/dirty.ext4"
    {
        printf 'journal_open -c -v 3\njournal_write -b %s %s/payload\n' "$data_block" "$scratch"
        case "$profile" in
            v3-revoke|v3-rewrite) printf 'journal_write -r %s\n' "$data_block" ;;
            v3-torn-revoke) printf 'journal_write -c -r %s\n' "$data_block" ;;
        esac
        if [ "$profile" = v3-stream ] || [ "$profile" = v3-rewrite ]; then
            cp "$scratch/payload" "$scratch/next-payload"
            printf R | dd of="$scratch/next-payload" conv=notrunc
            printf 'journal_write -b %s %s/next-payload\n' "$data_block" "$scratch"
            marker=Rc14-large-address
        elif [ "$profile" = v3-revoke ]; then
            marker=$original_marker
        fi
        printf 'journal_close\n'
    } > "$scratch/commands"
    "$tools/bin/debugfs" -w -f "$scratch/commands" "$scratch/dirty.ext4"
    "$tools/bin/debugfs" -R 'logdump -aS' "$scratch/dirty.ext4"
    dirty_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/dirty.ext4")
    test "$dirty_marker" = "$original_marker"
    cp "$scratch/dirty.ext4" "$scratch/reference.ext4"
    "$tools/bin/e2fsck" -p -E journal_only "$scratch/reference.ext4"
    "$tools/bin/e2fsck" -fn "$scratch/reference.ext4"
    recovered_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/reference.ext4")
    test "$recovered_marker" = "$marker"
    mv "$scratch/dirty.ext4" "$directory/journal-$profile.ext4"
    dd if="$scratch/reference.ext4" of="$scratch/reference-block" bs=4096 skip="$data_block" count=1
    mv "$scratch/reference-block" "$directory/journal-$profile.marker-block"
    sha256sum "$directory/journal-$profile.ext4" "$directory/journal-$profile.marker-block"
    if [ "$profile" = v3-stream ]; then
        journal_block=$("$tools/bin/debugfs" -R 'bmap <8> 0' "$scratch/reference.ext4")
        test "$journal_block" -gt 0
        dd if="$scratch/reference.ext4" of="$scratch/empty-journal-superblock" bs=4096 skip="$journal_block" count=1
        mv "$scratch/empty-journal-superblock" "$directory/journal-v3-stream.empty-superblock"
        sha256sum "$directory/journal-v3-stream.empty-superblock"
    fi
done

cargo test -p aster-ext4 jbd2::internal::encoder_tests::emit_unchecked_fixture_for_independent_replay -- --exact --ignored
cp "$directory/encoded-journal-unchecked.ext4" "$scratch/unchecked-recovery.ext4"
"$tools/bin/e2fsck" -p -E journal_only "$scratch/unchecked-recovery.ext4"
"$tools/bin/e2fsck" -fn "$scratch/unchecked-recovery.ext4"
unchecked_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/unchecked-recovery.ext4")
test "$unchecked_marker" = Qc14-basic
printf 'unchecked marker: %s\n' "$unchecked_marker"

cargo test -p aster-ext4 jbd2::internal::encoder_tests::emit_v3_fixture_for_independent_replay -- --exact --ignored
encoded="$directory/encoded-journal-v3.ext4"
sha256sum "$encoded"
cp "$encoded" "$scratch/encoder-recovery.ext4"
"$tools/bin/e2fsck" -p -E journal_only "$scratch/encoder-recovery.ext4"
cp "$scratch/encoder-recovery.ext4" "$scratch/encoder-check.ext4"
"$tools/bin/e2fsck" -fn "$scratch/encoder-check.ext4"
encoder_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/encoder-recovery.ext4")
test "$encoder_marker" = Qc14-large-address

cargo test -p aster-ext4 recovery::tests::prepares_after_the_journal_is_emptied -- --exact --ignored
checkpoint="$directory/after-journal-checkpoint.ext4"
sha256sum "$checkpoint"
cp "$checkpoint" "$scratch/checkpoint-recovery.ext4"
"$tools/bin/e2fsck" -p -E journal_only "$scratch/checkpoint-recovery.ext4"
"$tools/bin/e2fsck" -fn "$scratch/checkpoint-recovery.ext4"
checkpoint_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/checkpoint-recovery.ext4")
test "$checkpoint_marker" = Rc14-large-address


cargo test -p aster-ext4 recovery::tests::replays_home_blocks_before_checkpointing_and_retries_each_cut -- --exact --ignored
candidate="$directory/candidate-journal-checkpoint.ext4"
sha256sum "$candidate"
cp "$candidate" "$scratch/candidate-recovery.ext4"
"$tools/bin/e2fsck" -p -E journal_only "$scratch/candidate-recovery.ext4"
"$tools/bin/e2fsck" -fn "$scratch/candidate-recovery.ext4"
candidate_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/candidate-recovery.ext4")
test "$candidate_marker" = Rc14-large-address

cargo test -p aster-ext4 recovery::tests::marks_checksumming_filesystem_clean_after_durable_checkpoint -- --exact --ignored
recovered="$directory/candidate-journal-recovered.ext4"
sha256sum "$recovered"
cp "$recovered" "$scratch/candidate-clean.ext4"
"$tools/bin/e2fsck" -fn "$scratch/candidate-clean.ext4"
recovered_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/candidate-clean.ext4")
test "$recovered_marker" = Rc14-large-address

cargo test -p aster-ext4 recovery::tests::publishes_ordered_transaction_and_recovers_each_failure_cut -- --exact --ignored
published="$directory/candidate-journal-published.ext4"
cp "$published" "$scratch/published-recovery.ext4"
"$tools/bin/e2fsck" -p -E journal_only "$scratch/published-recovery.ext4"
"$tools/bin/e2fsck" -fn "$scratch/published-recovery.ext4"
published_marker=$("$tools/bin/debugfs" -R 'cat /marker.txt' "$scratch/published-recovery.ext4")
test "$published_marker" = Qc14-large-address
printf 'published marker: %s\n' "$published_marker"
