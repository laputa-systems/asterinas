1..112
ok 1
ok 2
ok 3
ok 4
ok 5
not ok 6 - tried 'symlink pjdfstest_f7b50d7900291a843810790e843a6b8e pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got EOPNOTSUPP
not ok 7 - tried 'lstat pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 type', expected symlink, got ENOENT
not ok 8 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 9
not ok 10 - tried 'mkfifo pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 0644', expected 0, got ENOTDIR
not ok 11 - tried 'lstat pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 type', expected fifo, got ENOENT
not ok 12 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 13
not ok 14 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 b 0644 1 2', expected 0, got ENOTDIR
not ok 15 - tried 'lstat pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 type', expected block, got ENOENT
not ok 16 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 17
not ok 18 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 c 0644 1 2', expected 0, got ENOTDIR
not ok 19 - tried 'lstat pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 type', expected char, got ENOENT
not ok 20 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 21
not ok 22 - tried 'bind pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got EOPNOTSUPP
not ok 23 - tried 'lstat pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 type', expected socket, got ENOENT
not ok 24 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 25
ok 26
ok 27
ok 28
not ok 29
ok 30
not ok 31 - tried 'mkfifo pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 0644', expected 0, got ENOTDIR
not ok 32 - tried 'link pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 33 - tried 'unlink pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 34
not ok 35 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 36 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 b 0644 1 2', expected 0, got ENOTDIR
not ok 37 - tried 'link pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 38 - tried 'unlink pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 39
not ok 40 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 41 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 c 0644 1 2', expected 0, got ENOTDIR
not ok 42 - tried 'link pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 43 - tried 'unlink pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 44
not ok 45 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 46 - tried 'bind pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got EOPNOTSUPP
not ok 47 - tried 'link pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 48 - tried 'unlink pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 49
not ok 50 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 51
ok 52
ok 53
ok 54
not ok 55 - tried 'mkfifo pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 0644', expected 0, got ENOTDIR
ok 56
not ok 57
not ok 58 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 59 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 b 0644 1 2', expected 0, got ENOTDIR
ok 60
not ok 61
not ok 62 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 63 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08 c 0644 1 2', expected 0, got ENOTDIR
ok 64
not ok 65
not ok 66 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
not ok 67 - tried 'bind pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got EOPNOTSUPP
ok 68
not ok 69
not ok 70 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08', expected 0, got ENOENT
ok 71
ok 72
ok 73
not ok 74
not ok 75
ok 76
ok 77
not ok 78 - tried 'mkfifo pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e 0644', expected 0, got ENOTDIR
not ok 79 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 80
not ok 81
ok 82
ok 83
not ok 84 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e b 0644 1 2', expected 0, got ENOTDIR
not ok 85 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 86
not ok 87
ok 88
ok 89
not ok 90 - tried 'mknod pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e c 0644 1 2', expected 0, got ENOTDIR
not ok 91 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 92
not ok 93
ok 94
ok 95
not ok 96 - tried 'bind pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got EOPNOTSUPP
not ok 97 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 98
not ok 99
ok 100
ok 101
not ok 102 - tried 'symlink test pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got EOPNOTSUPP
not ok 103 - tried 'unlink pjdfstest_7c99baecd8ea4ed0d86d1d2fff836f08/pjdfstest_f7b50d7900291a843810790e843a6b8e', expected 0, got ENOENT
not ok 104
not ok 105
ok 106
ok 107
ok 108
ok 109
not ok 110
ok 111
ok 112
