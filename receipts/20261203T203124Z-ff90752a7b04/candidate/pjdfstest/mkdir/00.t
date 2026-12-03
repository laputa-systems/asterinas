1..36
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
not ok 18 - tried '-u 65534 -g 65534 mkdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e 0755', expected 0, got EACCES
not ok 19 - tried 'lstat pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e uid,gid', expected 65534,65534, got ENOENT
not ok 20 - tried 'rmdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e', expected 0, got ENOENT
not ok 21 - tried '-u 65534 -g 65533 mkdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e 0755', expected 0, got EACCES
not ok 22 - tried 'lstat pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e uid,gid', expected 65534,6553[34], got ENOENT
not ok 23 - tried 'rmdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e', expected 0, got ENOENT
not ok 24 - tried 'chmod . 0777', expected 0, got EROFS
not ok 25 - tried '-u 65533 -g 65532 mkdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e 0755', expected 0, got EACCES
not ok 26 - tried 'lstat pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e uid,gid', expected 65533,6553[24], got ENOENT
not ok 27 - tried 'rmdir pjdfstest_4e5d66cd059b70b7a1531e878eff5f9e', expected 0, got ENOENT
not ok 28 - tried 'chown . 0 0', expected 0, got EROFS
ok 29
not ok 30
not ok 31
not ok 32
not ok 33
not ok 34
ok 35
ok 36
