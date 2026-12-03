1..202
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
not ok 11 - tried 'chmod pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 0201', expected 0, got EROFS
not ok 12 - tried 'chown pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 65534 65533', expected 0, got EROFS
not ok 13 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,mode,nlink,uid,gid', expected regular,0201,3,65534,65533, got regular,0644,3,0,0
not ok 14 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected regular,0201,3,65534,65533, got regular,0644,3,0,0
not ok 15 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected regular,0201,3,65534,65533, got regular,0644,3,0,0
ok 16
ok 17
not ok 18 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected regular,0201,2,65534,65533, got regular,0644,2,0,0
not ok 19 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected regular,0201,2,65534,65533, got regular,0644,2,0,0
ok 20
ok 21
not ok 22 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected regular,0201,1,65534,65533, got regular,0644,1,0,0
ok 23
ok 24
ok 25
ok 26
ok 27
not ok 28 - tried 'mkfifo pjdfstest_0601913d194f8c2dbac46ceea8ecb590 0644', expected 0, got ENOTDIR
not ok 29 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected fifo,1, got ENOENT
not ok 30 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 31 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected fifo,2, got ENOENT
not ok 32 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected fifo,2, got ENOENT
not ok 33 - tried 'link pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
not ok 34 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected fifo,3, got ENOENT
not ok 35 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected fifo,3, got ENOENT
not ok 36 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,nlink', expected fifo,3, got ENOENT
not ok 37 - tried 'chmod pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 0201', expected 0, got ENOENT
not ok 38 - tried 'chown pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 65534 65533', expected 0, got ENOENT
not ok 39 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,mode,nlink,uid,gid', expected fifo,0201,3,65534,65533, got ENOENT
not ok 40 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected fifo,0201,3,65534,65533, got ENOENT
not ok 41 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected fifo,0201,3,65534,65533, got ENOENT
not ok 42 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
ok 43
not ok 44 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected fifo,0201,2,65534,65533, got ENOENT
not ok 45 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected fifo,0201,2,65534,65533, got ENOENT
not ok 46 - tried 'unlink pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
ok 47
not ok 48 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected fifo,0201,1,65534,65533, got ENOENT
ok 49
not ok 50 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
ok 51
ok 52
ok 53
not ok 54 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 b 0644 1 2', expected 0, got ENOTDIR
not ok 55 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected block,1, got ENOENT
not ok 56 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 57 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected block,2, got ENOENT
not ok 58 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected block,2, got ENOENT
not ok 59 - tried 'link pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
not ok 60 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected block,3, got ENOENT
not ok 61 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected block,3, got ENOENT
not ok 62 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,nlink', expected block,3, got ENOENT
not ok 63 - tried 'chmod pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 0201', expected 0, got ENOENT
not ok 64 - tried 'chown pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 65534 65533', expected 0, got ENOENT
not ok 65 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,mode,nlink,uid,gid', expected block,0201,3,65534,65533, got ENOENT
not ok 66 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected block,0201,3,65534,65533, got ENOENT
not ok 67 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected block,0201,3,65534,65533, got ENOENT
not ok 68 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
ok 69
not ok 70 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected block,0201,2,65534,65533, got ENOENT
not ok 71 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected block,0201,2,65534,65533, got ENOENT
not ok 72 - tried 'unlink pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
ok 73
not ok 74 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected block,0201,1,65534,65533, got ENOENT
ok 75
not ok 76 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
ok 77
ok 78
ok 79
not ok 80 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 c 0644 1 2', expected 0, got ENOTDIR
not ok 81 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected char,1, got ENOENT
not ok 82 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 83 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected char,2, got ENOENT
not ok 84 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected char,2, got ENOENT
not ok 85 - tried 'link pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
not ok 86 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected char,3, got ENOENT
not ok 87 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected char,3, got ENOENT
not ok 88 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,nlink', expected char,3, got ENOENT
not ok 89 - tried 'chmod pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 0201', expected 0, got ENOENT
not ok 90 - tried 'chown pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 65534 65533', expected 0, got ENOENT
not ok 91 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,mode,nlink,uid,gid', expected char,0201,3,65534,65533, got ENOENT
not ok 92 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected char,0201,3,65534,65533, got ENOENT
not ok 93 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected char,0201,3,65534,65533, got ENOENT
not ok 94 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
ok 95
not ok 96 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected char,0201,2,65534,65533, got ENOENT
not ok 97 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected char,0201,2,65534,65533, got ENOENT
not ok 98 - tried 'unlink pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
ok 99
not ok 100 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected char,0201,1,65534,65533, got ENOENT
ok 101
not ok 102 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
ok 103
ok 104
ok 105
not ok 106 - tried 'bind pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got EOPNOTSUPP
not ok 107 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected socket,1, got ENOENT
not ok 108 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 109 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected socket,2, got ENOENT
not ok 110 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected socket,2, got ENOENT
not ok 111 - tried 'link pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
not ok 112 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,nlink', expected socket,3, got ENOENT
not ok 113 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,nlink', expected socket,3, got ENOENT
not ok 114 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,nlink', expected socket,3, got ENOENT
not ok 115 - tried 'chmod pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 0201', expected 0, got ENOENT
not ok 116 - tried 'chown pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 65534 65533', expected 0, got ENOENT
not ok 117 - tried 'lstat pjdfstest_0601913d194f8c2dbac46ceea8ecb590 type,mode,nlink,uid,gid', expected socket,0201,3,65534,65533, got ENOENT
not ok 118 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected socket,0201,3,65534,65533, got ENOENT
not ok 119 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected socket,0201,3,65534,65533, got ENOENT
not ok 120 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
ok 121
not ok 122 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected socket,0201,2,65534,65533, got ENOENT
not ok 123 - tried 'lstat pjdfstest_49a404e4988b678e613b638d27573dd4 type,mode,nlink,uid,gid', expected socket,0201,2,65534,65533, got ENOENT
not ok 124 - tried 'unlink pjdfstest_49a404e4988b678e613b638d27573dd4', expected 0, got ENOENT
ok 125
not ok 126 - tried 'lstat pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6 type,mode,nlink,uid,gid', expected socket,0201,1,65534,65533, got ENOENT
ok 127
not ok 128 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
ok 129
ok 130
ok 131
ok 132
ok 133
not ok 134
not ok 135
not ok 136
ok 137
ok 138
not ok 139 - tried 'mkfifo pjdfstest_0601913d194f8c2dbac46ceea8ecb590 0644', expected 0, got ENOTDIR
not ok 140 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 141
not ok 142
not ok 143
not ok 144 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 145 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 146 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 b 0644 1 2', expected 0, got ENOTDIR
not ok 147 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 148
not ok 149
not ok 150
not ok 151 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 152 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 153 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 c 0644 1 2', expected 0, got ENOTDIR
not ok 154 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 155
not ok 156
not ok 157
not ok 158 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 159 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 160 - tried 'bind pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got EOPNOTSUPP
not ok 161 - tried 'link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
not ok 162
not ok 163
not ok 164
not ok 165 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 166 - tried 'unlink pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected 0, got ENOENT
ok 167
not ok 168 - tried '-- chown pjdfstest_0601913d194f8c2dbac46ceea8ecb590 65534 -1', expected 0, got EROFS
not ok 169 - tried '-u 65534 link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected EACCES, got EPERM
ok 170
ok 171
ok 172
ok 173
not ok 174 - tried 'mkfifo pjdfstest_0601913d194f8c2dbac46ceea8ecb590 0644', expected 0, got ENOTDIR
not ok 175 - tried '-- chown pjdfstest_0601913d194f8c2dbac46ceea8ecb590 65534 -1', expected 0, got ENOENT
not ok 176 - tried '-u 65534 link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected EACCES, got ENOENT
not ok 177
ok 178
ok 179
not ok 180 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 181 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 b 0644 1 2', expected 0, got ENOTDIR
not ok 182 - tried '-- chown pjdfstest_0601913d194f8c2dbac46ceea8ecb590 65534 -1', expected 0, got ENOENT
not ok 183 - tried '-u 65534 link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected EACCES, got ENOENT
not ok 184
ok 185
ok 186
not ok 187 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 188 - tried 'mknod pjdfstest_0601913d194f8c2dbac46ceea8ecb590 c 0644 1 2', expected 0, got ENOTDIR
not ok 189 - tried '-- chown pjdfstest_0601913d194f8c2dbac46ceea8ecb590 65534 -1', expected 0, got ENOENT
not ok 190 - tried '-u 65534 link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected EACCES, got ENOENT
not ok 191
ok 192
ok 193
not ok 194 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
not ok 195 - tried 'bind pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got EOPNOTSUPP
not ok 196 - tried '-- chown pjdfstest_0601913d194f8c2dbac46ceea8ecb590 65534 -1', expected 0, got ENOENT
not ok 197 - tried '-u 65534 link pjdfstest_0601913d194f8c2dbac46ceea8ecb590 pjdfstest_0c432921bf9101e762f98ee3ee3bd9e6', expected EACCES, got ENOENT
not ok 198
ok 199
ok 200
not ok 201 - tried 'unlink pjdfstest_0601913d194f8c2dbac46ceea8ecb590', expected 0, got ENOENT
ok 202
