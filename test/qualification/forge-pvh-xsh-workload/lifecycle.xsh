use qt

proc test_spawn_wait_exit_statuses(ctx: qt.Ctx) {
  let clean = qt.run_script(ctx, "print \"child-ok\"\n")?
  assert clean.success and clean.status == 0 and clean.stdout == "child-ok\n" and clean.stderr == ""
  let seven = qt.run_script(ctx, "exit 7\n")?
  assert !seven.success and seven.status == 7
  let failed = qt.run_script(ctx, "let _ = p\"/xsh-workload-missing\".read_text()?\n")?
  assert failed.status == 3 and "err: fs-read: " in failed.stderr, failed.stderr
  let rejected = qt.run_script(ctx, "let x: Int = \"text\"\n")?
  assert rejected.status == 2 and "err[check." in rejected.stderr
  let script = qt.temp_file(ctx, name: "exit-code.xsh", contents: b"cli main(code: Int) { exit code }\n")?
  var handles: List[ProcessHandle] = []
  for code in range(8) {
    let argv = [ctx.exe.display(), script.display(), "--", f"{code + 10}"]
    handles += [spawn process.command_argv(ctx.exe, argv)?]
  }
  let statuses = wait handles?
  assert statuses.len() == 8
  for code in range(8) {
    assert statuses[code].exited_with(code + 10)
  }
}

proc test_signals_terminate_children(ctx: qt.Ctx) {
  let sleeper = qt.temp_file(ctx, name: "sleeper.xsh", contents: b"cli main(ready: Path) {\n  defer { print \"cleanup\" }\n  ready.write(\"ready\")?\n  time.sleep(30s)\n  exit 9\n}\n")?
  for signal in ["TERM", "INT", "KILL"] {
    let out = qt.temp_path(ctx, name: f"sleeper-{signal}.out")
    let ready = qt.temp_path(ctx, name: f"sleeper-{signal}.ready")
    let argv = [ctx.exe.display(), sleeper.display(), "--", ready.display()]
    let handle = spawn process.command_argv(ctx.exe, argv, stdout: out)?
    var waited = 0
    while !(ready.exists() ?? false) and waited < 1000 {
      time.sleep(10ms)
      waited += 1
    }
    process.kill(handle.pid, signal: signal)
    let status = wait handle?
    if signal == "KILL" {
      assert status.signaled(), f"{signal} did not terminate the child"
      assert status.signal_number()? == 9
      assert out.read_text()? == ""
    } else {
      assert status.exited_with(3), f"{signal} did not end the child with the shutdown status"
      assert out.read_text()? == "cleanup\n"
    }
  }
}

proc test_pipeline_reaches_eof(ctx: qt.Ctx) {
  let producer = qt.temp_file(ctx, name: "producer.xsh", contents: b"cli main(count: Int) {\n  for i in range(count) { print f\"line {i} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\" }\n}\n")?
  let counter = qt.temp_file(ctx, name: "counter.xsh", contents: b"let data = io.stdin_text()?\nvar lines = 0\nfor line in data.split(\"\\n\") { lines += 1 when line != \"\" }\nprint f\"{lines} {data.byte_len()}\"\n")?
  let exe = ctx.exe.display()
  let source = f"run {exe} {producer.display()} 20000 | run /bin/cat | run {exe} {counter.display()}\n"
  let output = qt.expect(ctx, source, 0)?
  assert output.stdout == "20000 2188890\n", output.stdout
}

proc test_files_and_directories(ctx: qt.Ctx) {
  let root = qt.temp_dir(ctx, name: "fs-ops")?
  let nested = fp"{root}/a/b/c"
  nested.mkdir(parents: true)?
  let file = fp"{nested}/data.bin"
  let payload = b"\x00\x01asterinas\xff\n"
  file.write(payload)?
  assert file.read_bytes()? == payload
  assert file.metadata()?.size == payload.len()
  assert file.metadata()?.kind == "file"
  let moved = fp"{root}/a/moved.bin"
  fs.rename_noreplace(file, moved)?
  assert !file.exists()?
  assert moved.read_bytes()? == payload
  assert fs.rename_noreplace(moved, moved) is Err(_)
  let names = fs.children(fp"{root}/a")? |> map .name |> sort()
  assert names == ["b", "moved.bin"], names.join(",")
  for i in range(50) {
    fp"{nested}/f{i}".write(f"{i}")?
  }
  let walked = fs.walk(root, gitignore: false, hidden: true) |> where .kind == "file" |> count()
  assert walked == 51
  moved.remove(missing_ok: false)?
  assert moved.remove(missing_ok: false) is Err(_)
  fp"{root}/a".remove(missing_ok: false)?
  assert !fp"{root}/a".exists()?
  assert (fs.children(root)? |> count()) == 0
}

cli main(name: Str, exe: Path, tmp: Path) {
  let ctx = qt.Ctx(exe: exe, tmp: tmp, name: name)
  if name == "test_spawn_wait_exit_statuses" {
    test_spawn_wait_exit_statuses(ctx)
  } else if name == "test_signals_terminate_children" {
    test_signals_terminate_children(ctx)
  } else if name == "test_pipeline_reaches_eof" {
    test_pipeline_reaches_eof(ctx)
  } else if name == "test_files_and_directories" {
    test_files_and_directories(ctx)
  } else {
    fail f"unknown test {name}"
  }
  print f"PASS {name}"
}