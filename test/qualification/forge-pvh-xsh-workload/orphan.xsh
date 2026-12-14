cli main(exe: Path, dir: Path) {
  let sleeper = fp"{dir}/orphan-sleeper.xsh"
  sleeper.write("cli main(release: Path) {\n  var waited = 0\n  while !release.exists()? and waited < 3000 {\n    time.sleep(10ms)\n    waited += 1\n  }\n  exit 5\n}\n")?
  let release = fp"{dir}/orphan-release"
  let command = process.command_argv(exe, [exe.display(), sleeper.display(), "--", release.display()], detach: true)
  let orphan = spawn command?
  print f"{orphan.pid}"
}
