1..47
ok 1
ok 2
ok 3
ok 4
ok 5
ok 6
ok 7
ok 8
ok 9
ok 10
ok 11
ok 12
ok 13
ok 14
ok 15
ok 16
not ok 17 - tried 'chown . 65534 65534', expected 0, got EROFS
not ok 18 - tried '-u 65534 -g 65534 open pjdfstest_5840f550c6c214654c1d34a45b5a2b72 O_CREAT,O_WRONLY 0644', expected 0, got EACCES
not ok 19 - tried 'lstat pjdfstest_5840f550c6c214654c1d34a45b5a2b72 uid,gid', expected 65534,65534, got ENOENT
not ok 20 - tried 'unlink pjdfstest_5840f550c6c214654c1d34a45b5a2b72', expected 0, got ENOENT
not ok 21 - tried '-u 65534 -g 65533 open pjdfstest_5840f550c6c214654c1d34a45b5a2b72 O_CREAT,O_WRONLY 0644', expected 0, got EACCES
not ok 22 - tried 'lstat pjdfstest_5840f550c6c214654c1d34a45b5a2b72 uid,gid', expected 65534,6553[34], got ENOENT
not ok 23 - tried 'unlink pjdfstest_5840f550c6c214654c1d34a45b5a2b72', expected 0, got ENOENT
not ok 24 - tried 'chmod . 0777', expected 0, got EROFS
not ok 25 - tried '-u 65533 -g 65532 open pjdfstest_5840f550c6c214654c1d34a45b5a2b72 O_CREAT,O_WRONLY 0644', expected 0, got EACCES
not ok 26 - tried 'lstat pjdfstest_5840f550c6c214654c1d34a45b5a2b72 uid,gid', expected 65533,6553[24], got ENOENT
not ok 27 - tried 'unlink pjdfstest_5840f550c6c214654c1d34a45b5a2b72', expected 0, got ENOENT
not ok 28 - tried 'chown . 0 0', expected 0, got EROFS
ok 29
not ok 30
not ok 31
not ok 32
not ok 33
not ok 34
ok 35
ok 36
ok 37
ok 38
ok 39
ok 40
ok 41
ok 42
not ok 43
not ok 44
ok 45
ok 46
ok 47
