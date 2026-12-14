##! Guest stand-ins for the xsht native-test calls the ported cases use.

## Per-test context: the xsh executable, a scratch root and the test name.
export type Ctx = {exe: Path, tmp: Path, name: Str}

## A finished child script, shaped like the xsht `test.run_script` record.
export type Output = {success: Bool, status: Int, stdout: Str, stderr: Str}

## A fresh path under the test scratch root; nothing is created.
export proc temp_path(ctx: Ctx, name: Str = "") -> Path {
  let label = if name == "" { "tmp" } else { name.replace("/", with: "_") }
  var index = 1
  while fp"{ctx.tmp}/{label}-{index}".exists() ?? true {
    index += 1
  }
  fp"{ctx.tmp}/{label}-{index}"
}

## A fresh directory under the test scratch root.
export proc temp_dir(ctx: Ctx, name: Str = "") -> Result[Path, Error] {
  let dir = temp_path(ctx, name: name)
  dir.mkdir(parents: true)?
  Ok(dir)
}

## A fresh file under the test scratch root holding `contents`.
export proc temp_file(ctx: Ctx, name: Str = "", contents: Bytes = b"") -> Result[Path, Error] {
  let file = temp_path(ctx, name: name)
  file.write(contents)?
  Ok(file)
}

## Runs `source` as a script in a child xsh, as xsht `test.run_script` does.
export proc run_script(ctx: Ctx, source: Str, args: List[Union[Str, Path]] = [], stdin: Bytes = b"", name: Str = "script.xsh") -> Result[Output, Error] {
  let dir = temp_dir(ctx, name: "child")?
  let script = fp"{dir}/{name}"
  script.write(source)?
  let out = fp"{dir}/stdout"
  let err = fp"{dir}/stderr"
  var argv = [ctx.exe.display(), script.display(), "--"]
  for word in args {
    argv += [if word is Path { word.display() } else { word }]
  }
  let status = process.run(process.command_argv(ctx.exe, argv, stdin: stdin, stdout: out, stderr: err, timeout: 60s))?
  let code = status.exit_code() ?? 128 + (status.signal_number() ?? 0)
  Ok({success: status.ok, status: code, stdout: out.read_text()?, stderr: err.read_text()?})
}

## Runs `source` and fails unless the status and every output fragment match, as xsht `test.expect` does.
export proc expect(ctx: Ctx, source: Str, status: Int, stderr: List[Str] = [], stdout: List[Str] = [], args: List[Union[Str, Path]] = [], stdin: Bytes = b"", name: Str = "script.xsh") -> Result[Output, Error] {
  let output = run_script(ctx, source, args: args, stdin: stdin, name: name)?
  var mismatches: List[Str] = []
  if output.status != status {
    mismatches += [f"expected status {status}"]
  }
  for fragment in stderr {
    if fragment not in output.stderr {
      mismatches += [f"stderr does not contain {fragment}"]
    }
  }
  for fragment in stdout {
    if fragment not in output.stdout {
      mismatches += [f"stdout does not contain {fragment}"]
    }
  }
  if mismatches.len() > 0 {
    let joined = mismatches.join("; ")
    fail f"test.expect: {joined}\nstatus: {output.status}\nstdout:\n{output.stdout}\nstderr:\n{output.stderr}"
  }
  Ok(output)
}

## `expect` for a call whose output record the test discards.
export proc check(ctx: Ctx, source: Str, status: Int, stderr: List[Str] = [], stdout: List[Str] = [], args: List[Union[Str, Path]] = [], stdin: Bytes = b"", name: Str = "script.xsh") {
  let _ = expect(ctx, source, status, stderr: stderr, stdout: stdout, args: args, stdin: stdin, name: name)?
}

## Fails unless `source`, run as a child script, stops on an uncaught error of `kind`.
## Stands in for xsht `test.error_kind`, which the plain xsh runner cannot read in-process.
export proc error_kind(ctx: Ctx, kind: Str, source: Str) {
  let _ = expect(ctx, source, 3, stderr: [f"err: {kind}: "])?
}

## Fails the calling test with `message`, as xsht `test.fail` does.
export proc failed(message: Str = "test failed") {
  fail message
}

## Records a skip and stops the calling test, as xsht `test.skip` does.
export proc skip(ctx: Ctx, message: Str = "test skipped") {
  print f"SKIP {ctx.name}: {message}"
  fail f"skipped: {message}"
}
