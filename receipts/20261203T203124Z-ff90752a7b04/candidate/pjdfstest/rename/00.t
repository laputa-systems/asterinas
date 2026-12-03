1..122
ok 1
ok 2
not ok 3 - tried 'chmod pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got EROFS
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
not ok 17 - tried 'mkfifo pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOTDIR
not ok 18 - tried 'chmod pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOENT
not ok 19 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,mode,nlink', expected fifo,0644,1, got ENOENT
not ok 20 - tried 'rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected 0, got ENOENT
ok 21
not ok 22 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected fifo,ENOENT,0644,1, got ENOENT
not ok 23 - tried 'link pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 24 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected fifo,ENOENT,0644,2, got ENOENT
not ok 25 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected fifo,ENOENT,0644,2, got ENOENT
not ok 26 - tried 'rename pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 27 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected fifo,ENOENT,0644,2, got ENOENT
ok 28
not ok 29 - tried 'lstat pjdfstest_3e05caf3bf624cf550719630302f18f5 type,inode,mode,nlink', expected fifo,ENOENT,0644,2, got ENOENT
not ok 30 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 31 - tried 'unlink pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 32 - tried 'mknod pjdfstest_16230d270ea59f91abffb150bfe2218e b 0644 1 2', expected 0, got ENOTDIR
not ok 33 - tried 'chmod pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOENT
not ok 34 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,mode,nlink', expected block,0644,1, got ENOENT
not ok 35 - tried 'rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected 0, got ENOENT
ok 36
not ok 37 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected block,ENOENT,0644,1, got ENOENT
not ok 38 - tried 'link pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 39 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected block,ENOENT,0644,2, got ENOENT
not ok 40 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected block,ENOENT,0644,2, got ENOENT
not ok 41 - tried 'rename pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 42 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected block,ENOENT,0644,2, got ENOENT
ok 43
not ok 44 - tried 'lstat pjdfstest_3e05caf3bf624cf550719630302f18f5 type,inode,mode,nlink', expected block,ENOENT,0644,2, got ENOENT
not ok 45 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 46 - tried 'unlink pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 47 - tried 'mknod pjdfstest_16230d270ea59f91abffb150bfe2218e c 0644 1 2', expected 0, got ENOTDIR
not ok 48 - tried 'chmod pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOENT
not ok 49 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,mode,nlink', expected char,0644,1, got ENOENT
not ok 50 - tried 'rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected 0, got ENOENT
ok 51
not ok 52 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected char,ENOENT,0644,1, got ENOENT
not ok 53 - tried 'link pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 54 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected char,ENOENT,0644,2, got ENOENT
not ok 55 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected char,ENOENT,0644,2, got ENOENT
not ok 56 - tried 'rename pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 57 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected char,ENOENT,0644,2, got ENOENT
ok 58
not ok 59 - tried 'lstat pjdfstest_3e05caf3bf624cf550719630302f18f5 type,inode,mode,nlink', expected char,ENOENT,0644,2, got ENOENT
not ok 60 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 61 - tried 'unlink pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 62 - tried 'bind pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got EOPNOTSUPP
not ok 63 - tried 'chmod pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOENT
not ok 64 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,mode,nlink', expected socket,0644,1, got ENOENT
not ok 65 - tried 'rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected 0, got ENOENT
ok 66
not ok 67 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected socket,ENOENT,0644,1, got ENOENT
not ok 68 - tried 'link pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 69 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected socket,ENOENT,0644,2, got ENOENT
not ok 70 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode,nlink', expected socket,ENOENT,0644,2, got ENOENT
not ok 71 - tried 'rename pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
not ok 72 - tried 'lstat pjdfstest_16230d270ea59f91abffb150bfe2218e type,inode,mode,nlink', expected socket,ENOENT,0644,2, got ENOENT
ok 73
not ok 74 - tried 'lstat pjdfstest_3e05caf3bf624cf550719630302f18f5 type,inode,mode,nlink', expected socket,ENOENT,0644,2, got ENOENT
not ok 75 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 76 - tried 'unlink pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
ok 77
ok 78
ok 79
ok 80
ok 81
ok 82
ok 83
ok 84
not ok 85 - tried 'symlink pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected 0, got EOPNOTSUPP
not ok 86 - tried 'stat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode,mode', expected regular,17,0644, got ENOENT
not ok 87 - tried 'lstat pjdfstest_9584c68615803d84bc94b468b900cb86 type,inode', expected symlink,ENOENT, got ENOENT
not ok 88 - tried 'rename pjdfstest_9584c68615803d84bc94b468b900cb86 pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
ok 89
ok 90
not ok 91 - tried 'lstat pjdfstest_3e05caf3bf624cf550719630302f18f5 type,inode', expected symlink,ENOENT, got ENOENT
ok 92
not ok 93 - tried 'unlink pjdfstest_3e05caf3bf624cf550719630302f18f5', expected 0, got ENOENT
ok 94
ok 95
ok 96
ok 97
ok 98
ok 99
ok 100
ok 101
not ok 102 - tried 'mkfifo pjdfstest_16230d270ea59f91abffb150bfe2218e 0644', expected 0, got ENOTDIR
not ok 103 - tried '-u 65534 rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected EACCES, got ENOENT
not ok 104
not ok 105 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 106 - tried 'mknod pjdfstest_16230d270ea59f91abffb150bfe2218e b 0644 1 2', expected 0, got ENOTDIR
not ok 107 - tried '-u 65534 rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected EACCES, got ENOENT
not ok 108
not ok 109 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 110 - tried 'mknod pjdfstest_16230d270ea59f91abffb150bfe2218e c 0644 1 2', expected 0, got ENOTDIR
not ok 111 - tried '-u 65534 rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected EACCES, got ENOENT
not ok 112
not ok 113 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 114 - tried 'bind pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got EOPNOTSUPP
not ok 115 - tried '-u 65534 rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected EACCES, got ENOENT
not ok 116
not ok 117 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
not ok 118 - tried 'symlink test pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got EOPNOTSUPP
not ok 119 - tried '-u 65534 rename pjdfstest_16230d270ea59f91abffb150bfe2218e pjdfstest_9584c68615803d84bc94b468b900cb86', expected EACCES, got ENOENT
not ok 120
not ok 121 - tried 'unlink pjdfstest_16230d270ea59f91abffb150bfe2218e', expected 0, got ENOENT
ok 122
