cli main(child = false) {
  if child {
    let data = io.stdin_bytes()?
    io.write_stdout_bytes(data)?
    exit 7
  }
  let exe = p"./xsh"
  let jobs = [0, 1, 2, 3]
  let payloads = [b"0\0\xff", b"1\0\xff", b"2\0\xff", b"3\0\xff"]
  let handles = jobs |> map { |i|
    let payload = payloads[i]
    let command = process.command_argv(exe, [exe, p"./orchestrate.xsh", "--child"], stdin: payload, stdout: fp"tmp/job-{i}")
    spawn command?
  }
  for i in jobs {
    let handle = handles[i]
    assert (wait handle?).exited_with(7)
    let raw = fp"tmp/job-{i}"
    let done = fp"tmp/done-{i}"
    fs.rename_noreplace(raw, done)?
    assert !raw.exists()?
    assert done.read_bytes()? == payloads[i]
    done.remove(missing_ok: false)?
    assert !done.exists()?
  }
  print "four children verified"
}
