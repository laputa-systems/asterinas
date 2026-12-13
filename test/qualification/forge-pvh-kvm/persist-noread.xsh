cli main(phase = "write") {
  let record_path = p"/persist/xsh-clean-reboot.bin"
  let payload = b"aster-xsh-ext2\0\xff\n"
  assert phase == "write" or phase == "read" or phase == "blank" or phase == "noread"
  let action = if phase == "write" { "mount-rw" } else { "mount-ro" }
  assert process.run(process.command_argv(p"/disk-helper", ["disk-helper", action]))?.exited_with(0)
  if phase == "write" {
    assert !record_path.exists()?
    record_path.write(payload)?
    assert record_path.read_bytes()? == payload
    print "ASTER_XSH_DISK_WRITE_CLOSED_OK"
  } else if phase == "noread" {
    print "ASTER_XSH_DISK_NOREAD_OK"
  } else if phase == "read" {
    assert record_path.read_bytes()? == payload
    print "ASTER_XSH_DISK_FRESH_BOOT_READ_OK"
  } else {
    let rejected = record_path.read_bytes()
    assert rejected is Err(is NotFound)
    print "ASTER_XSH_DISK_BLANK_READ_REJECTED"
  }
  assert process.run(process.command_argv(p"/disk-helper", ["disk-helper", "unmount"]))?.exited_with(0)
  let _ = process.run(process.command_argv(p"/disk-helper", ["disk-helper", "poweroff"]))?
  fail "poweroff unexpectedly returned"
}