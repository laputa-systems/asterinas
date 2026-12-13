let data = io.stdin_bytes()?
io.write_stdout_bytes(data)?
if data.len() > 0 { exit 7 }
exit 0
