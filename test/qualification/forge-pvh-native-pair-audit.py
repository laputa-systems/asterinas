#!/usr/bin/env python3
# Exact opt0 diagnostic artifact audit (Python 3.9+, GNU nm, no dependencies).
# Invoke without Python optimizations: asserts enforce the evidence contract.
# Arguments: WORKSPACE LINK_OUTPUT MEMORY_OBJECT QUARTET_OBJECT
# WORKSPACE contains link-capsule/ (SHA256SUMS and normalized argv) and
# sysroot/ (the three hash-pinned archive inputs).
# LINK_OUTPUT contains kernel.map, kernel.deps and guest.raw.elf.
import collections, hashlib, os, pathlib as P, re, struct as S, subprocess, sys
w,o,m,d=map(P.Path,sys.argv[1:])
c=w/'link-capsule'; manifest=dict(line.split('  ',1)[::-1] for line in (c/'SHA256SUMS').read_text().splitlines())
base='/work/tc09/lib/rustlib/x86_64-unknown-none/lib/'
runtime={'/mnt/replay-output/memory/mem-forge.o':(m,'cf6cd4444492d6369a7c75bf710e24e7b635e52e6449d2515d62bf2f7afa8139', 'memcpy memmove memset memcmp strlen'),
 '/mnt/replay-output/division/forge-i128-div-quartet.o':(d,'4f33f989d9ea85cd70528d7049e586152b16a78104e4b73b27662cdd31465f9d', '__divti3 __modti3 __udivti3 __umodti3')}
sysroots={base+'libcore-2c2044010f3fdaf7.rlib':'28d50a021b9a91876852f8ce14090807a58094d00f5e6906a662c454f37cd804',
 base+'liballoc-4726be96f0d1a99a.rlib':'97dc449dd1e5ef5241b7b2b28a9514046cfe34f9a7def948d8f87b89ad1b280f',
 base+'libcompiler_builtins-ec5498c06180fc36.rlib':'7d379443662112d5b4cd8314051512927a0d7cbc21bfc0043f8b0a949dfef870'}
carrier=next(x for x in sysroots if '/libcompiler_builtins' in x)
def unpack(f,x,off=0): return S.unpack_from('<'+f,x,off)
def parse(x):
 assert x[:7]==b'\x7fELF\x02\x01\x01' and unpack('HH',x,16)==(1,62)
 o=unpack('Q',x,40)[0]; n,z,si=unpack('HHH',x,58); assert n==64 and z>0
 h=[unpack('IIQQQQIIQQ',x,o+i*n) for i in range(z)]
 ss=h[si]
 names=[x[ss[4]+r[0]:x.index(0,ss[4]+r[0])].decode() for r in h]
 assert not any('.llvm.lto' in s or '.llvmbc' in s or '.llvmcmd' in s for s in names)
 return h,names
def members(raw):
 if raw[:8]!=b'!<arch>\n': yield '',raw; return
 i=8
 while i<len(raw):
  h=raw[i:i+60]; assert h[58:60]==b'`\n'
  n=int(h[48:58]); p=raw[i+60:i+60+n]; i+=60+n+(n&1)
  name=h[:16].decode().strip()
  if name not in ('/','//','/SYM64/'): yield name,p
 assert i==len(raw)
primary=(o/'kernel.deps').read_text().split('\n\n',1)[0].splitlines()[1:]
deps=[x.removesuffix(' \\').strip() for x in primary]
args=[a.decode() for a in (c/'replay-input/argv.nul').read_bytes().split(b'\0') if a]
expected={s for s in args if s.endswith(('.o','.a','.rlib'))}|set(runtime)|{'x86_64.ld'}
assert len(deps)==len(set(deps)) and set(deps)==expected, (set(deps)-expected,expected-set(deps))
elf_count=0
for x in deps:
 if x=='x86_64.ld': f=next(k for k in manifest if k.endswith('/x86_64.ld')); p=c/f; sha=manifest[f]
 elif x in runtime: p,sha,_=runtime[x]
 elif x in sysroots: p=w/'sysroot'/P.Path(x).name; sha=sysroots[x]
 else: assert x.startswith('/mnt/'); f=x[5:]; p=c/f; sha=manifest[f]
 raw=p.read_bytes()
 assert hashlib.sha256(raw).hexdigest()==sha, x
 if x=='x86_64.ld': continue
 for name,data in members(raw):
  try: hh,nn=parse(data)
  except AssertionError: raise AssertionError((x,name,data[:12]))
  if x==carrier: assert '.rmeta' in nn and not any(s[2]&4 and s[5] for s in hh)
  elf_count+=1
print(f'{len(deps)} exact LLD items; {elf_count} ELF64 x86_64 relocatable members; zero stock executable objects or LLVM bitcode')
sections=collections.defaultdict(dict)
owners=collections.defaultdict(list)
pair={x:0 for x in sysroots}
with (o/'kernel.map').open() as f:
 for line in f:
  p=line.split()
  if len(p)<5: continue
  mt=re.fullmatch(r'(.+):\((.+)\)',p[4])
  if not mt: continue
  x,n=mt.groups()
  if int(p[2],16)==0: continue
  if x in runtime:
   assert n not in sections[x], n
   sections[x][n]=(int(p[0],16),int(p[2],16))
  for q in pair:
   if x.startswith(q+'('): pair[q]+=1
  if n.startswith('.text.'): owners[n[6:]].append(x)
assert pair[carrier]==0 and all(pair[x]>0 for x in pair if x!=carrier), pair
linked={}
for line in subprocess.check_output(['nm','--defined-only',str(o/'guest.raw.elf')],text=True).splitlines():
 v=line.split()
 if len(v)==3: linked.setdefault(v[2],[]).append(int(v[0],16))
for x,(p,sha,roots_s) in runtime.items():
 data=p.read_bytes(); h,names=parse(data); by={n:i for i,n in enumerate(names)}
 retained=sections[x]; active={by[s] for s in retained if s in by and h[by[s]][2]&2 and s!='.eh_frame'}
 roots=roots_s.split()
 for r in roots:
  assert owners[r]==[x] and linked[r]==[retained['.text.'+r][0]], (r,owners[r],linked[r])
 graph=collections.defaultdict(set)
 for i,e in enumerate(h):
  if e[1] not in (4,9) or e[7] not in active: continue
  assert e[1]==4 and e[9]==24
  sym=h[e[6]]
  for off in range(e[4],e[4]+e[5],24):
   _,info,_=unpack('QQq',data,off)
   target=unpack('IBBHQQ',data,sym[4]+(info>>32)*sym[9])[3]
   assert target in active, (p,names[e[7]],names[target] if target<len(names) else target)
   graph[e[7]].add(target)
 seen=set(); pending=[by['.text.'+r] for r in roots]
 while pending:
  t=pending.pop()
  if t in seen: continue
  seen.add(t); pending.extend(graph[t]-seen)
 assert active==seen, [names[i] for i in active-seen]
 print(f'{p.name}: {len(roots)} unique linked roots, {len(active)} retained allocatable sections reachable, {sum(map(len,graph.values()))} closed relocation edges')
assert not subprocess.check_output(['nm','-u',str(o/'guest.raw.elf')],text=True).strip()
print('native core/alloc map contributions:',[pair[x] for x in pair if x!=carrier])
