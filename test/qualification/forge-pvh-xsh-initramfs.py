import hashlib, pathlib, stat, sys
from qualcore.initramfs import CpioEntry,newc_archive,probe_entries
xsh, script, dest = map(pathlib.Path,sys.argv[1:4])
kind=sys.argv[4]; expected=sys.argv[5]
image=xsh.read_bytes()
assert hashlib.sha256(image).hexdigest()==expected
code=script.read_bytes()
entries=[x for x in probe_entries(image,b'') if x.name not in ('qual','qual/input.txt')]
entries.append(CpioEntry('tmp',stat.S_IFDIR|0o1777))
if kind=='negative':
 entries=[e for e in entries if e.name!='init']
else:
 assert kind in ('startup','sqlite')
 entries.append(CpioEntry(f'{kind}.xsh',stat.S_IFREG|0o644,code))
data=newc_archive(entries)
with dest.open('xb') as out: out.write(data)
print(hashlib.sha256(data).hexdigest(),kind)
