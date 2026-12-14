type Case = {id: Str, kind: Str, script: Str, args: List[Str], expected: Str}

proc show(label: Str, file: Path) {
  let text = file.read_text() ?? "<unreadable>"
  print f"--- {label} ---"
  print $text
}

proc reap_orphan(exe: Path, maker: Str, dir: Path) -> Result[Str, Error] {
  let me = process.current_pid()?
  unix.pid1_setup([], subreaper: me != 1, allow_non_pid1: me != 1)?
  let out = fp"{dir}/stdout"
  let made = spawn process.command_argv(exe, [exe.display(), maker, "--", exe.display(), dir.display()], stdin: b"", stdout: out, detach: true)?
  var orphan = -1
  var maker_reaped = false
  var polls = 0
  while polls < 300 {
    polls += 1
    let event = unix.wait_pid1_event(timeout: 100ms)?
    for child in event.children {
      if child.pid == made.pid {
        if !child.status.exited_with(0) {
          return Ok("orphan maker failed")
        }
        maker_reaped = true
      } else if child.pid == orphan {
        return Ok(if child.status.exited_with(5) { "reaped" } else { "orphan ended with an unexpected status" })
      }
    }
    if maker_reaped and orphan < 0 {
      orphan = out.read_text()?.trim().parse_int()?
      let rows = process.list()? |> where .pid == orphan
      if rows.len() != 1 {
        return Ok(f"orphan {orphan} not listed")
      }
      if rows[0].parent_pid != me {
        return Ok(f"orphan {orphan} has parent {rows[0].parent_pid}, not {me}")
      }
      fp"{dir}/orphan-release".write("go")?
    }
  }
  let rows = process.list()? |> where .pid >= made.pid
  let table = [f"{r.pid}:{r.parent_pid}:{r.status}" for r in rows].join(",")
  if !maker_reaped {
    return Ok(f"maker {made.pid} not reaped within 30 s; pid:parent:status {table}")
  }
  Ok(f"orphan {orphan} not reaped within 30 s; pid:parent:status {table}")
}

cli main(manifest = p"/w/cases.json", exe = p"/init", tmp = p"/tmp/wl", corrupt = "", phase = "cases") {
  if process.current_pid()? == 1 and !p"/proc/self".exists()? {
    linux.mount(b"proc", p"/proc", fstype: "proc")?
    print "ASTER_XSH_WL_INIT mounted /proc"
  }
  let cases = json.read(manifest)?.require(List[Case])?
  tmp.mkdir(parents: true)?
  var passed = 0
  var failed = 0
  var skipped = 0
  var index = 0
  for item in cases {
    let wanted = if item.kind == "pid1-orphan" { phase == "orphan" } else { phase == "cases" }
    if !wanted {
      continue
    }
    index += 1
    let dir = fp"{tmp}/{index}"
    dir.mkdir(parents: true)?
    let out = fp"{dir}/stdout"
    let err = fp"{dir}/stderr"
    var argv = [exe.display(), item.script, "--"]
    if item.kind == "test" {
      argv += [item.args[0], exe.display(), fp"{dir}/scratch".display()]
      fp"{dir}/scratch".mkdir()?
    } else {
      argv += item.args
    }
    if item.kind == "pid1-orphan" {
      let outcome = reap_orphan(exe, item.script, dir)?
      let verdict = if outcome == "reaped" { "PASS" } else { "FAIL" }
      print f"ASTER_XSH_WL_{verdict} {item.id} parent={process.current_pid()?} outcome={outcome}"
      if verdict == "PASS" { passed += 1 } else { failed += 1 }
      continue
    }
    let started = time.monotonic()?
    let status = process.run(process.command_argv(exe, argv, cwd: dir, stdin: b"", stdout: out, stderr: err, timeout: 300s))?
    let elapsed_ms = (time.monotonic()? - started) / 1000000
    let code = status.exit_code() ?? 128 + (status.signal_number() ?? 0)
    let stdout = out.read_bytes()?
    var verdict = "FAIL"
    if item.kind == "test" {
      let text = out.read_text()?
      if code == 0 and f"PASS {item.args[0]}\n" in text {
        verdict = "PASS"
      } else if f"SKIP {item.args[0]}: " in text {
        verdict = "SKIP"
      }
    } else {
      var expected = fp"{item.expected}".read_bytes()?
      if item.id == corrupt {
        expected = b"deliberate mismatch\n"
      }
      if code == 0 and stdout == expected and err.read_bytes()? == b"" {
        verdict = "PASS"
      }
    }
    print f"ASTER_XSH_WL_{verdict} {item.id} status={code} ms={elapsed_ms}"
    if verdict == "PASS" {
      passed += 1
    } else if verdict == "SKIP" {
      skipped += 1
      show("stdout", out)
    } else {
      failed += 1
      show("stdout", out)
      show("stderr", err)
    }
  }
  print f"ASTER_XSH_WL_SUMMARY passed={passed} failed={failed} skipped={skipped} total={index}"
  exit 1 when failed > 0
}