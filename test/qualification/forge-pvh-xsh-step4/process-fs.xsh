cli main(exe = p"/init", child = p"/child.xsh", root = p"/tmp", expected = 7) {
  let payload = b"step4\0pipe\xff\n"
  let raw = fp"{root}/owned-step4.raw"
  let renamed = fp"{root}/owned-step4.renamed"
  assert !raw.exists()?
  assert !renamed.exists()?
  let command = process.command_argv(exe, [exe, child], stdin: payload, stdout: raw)
  let handle = spawn command?
  assert handle.pid > 1
  let status = wait handle?
  assert status.exited_with(expected)
  assert raw.read_bytes()? == payload
  let empty = process.command_argv(exe, [exe, child], stdin: b"", stdout: renamed)
  let empty_handle = spawn empty?
  assert (wait empty_handle?).exited_with(0)
  assert renamed.read_bytes()? == b""
  renamed.remove(missing_ok: false)?
  assert !renamed.exists()?
  print "ASTER_STEP4_SPAWN_REAP_7_0_EOF_OK"
  fs.rename_noreplace(raw, renamed)?
  assert !raw.exists()?
  assert renamed.read_bytes()? == payload
  renamed.remove(missing_ok: false)?
  assert !renamed.exists()?
  print "ASTER_STEP4_CREATE_READ_RENAME_UNLINK_OK"
}
