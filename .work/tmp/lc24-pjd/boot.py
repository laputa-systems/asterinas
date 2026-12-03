import fcntl, hashlib, json, subprocess, sys, time
from pathlib import Path
root = Path.cwd()
w = root / '.work/tmp/lc24-pjd'
role = sys.argv[1]
config = json.loads((root/'test/qualification/inputs.lock.json').read_text())
if role == 'linux':
    kernel = root/'test/qualification/linux/bzImage'
    expected = config['linux']['bzimage_sha256']
else:
    kernel = root/config['asterinas_build']['rw_kernel_path']
    expected = config['asterinas_build']['rw_kernel_sha256']
assert hashlib.sha256(kernel.read_bytes()).hexdigest() == expected
image = w/(role+'.ext4')
subprocess.run(['cp','-cL',root/'target/qualification/inputs/cache/adapter-disk.ext4',image],check=True)
log = w/(role+'.log')
with (root/'target/qualification/vm.lock').open('a') as lock, log.open('wb') as out:
    fcntl.flock(lock,fcntl.LOCK_EX)
    cmd = ['qemu-system-x86_64','-machine','q35','-accel','tcg','-cpu','max','-smp','2','-m','1024','-nic','none','-no-reboot','-display','none','-monitor','none','-serial','stdio','-kernel',str(kernel),'-initrd',str(w/'guest.cpio.gz'),'-append','console=ttyS0 earlycon loglevel=error panic=-1','-drive',f'file={image},format=raw,if=none,id=testdisk','-device','virtio-blk-pci,drive=testdisk,disable-legacy=on,disable-modern=off']
    p=subprocess.Popen(cmd,stdout=out,stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL)
    try:
        end=time.monotonic()+900
        while time.monotonic()<end:
            lines=log.read_text(errors='replace').splitlines()
            if any('LC24_PJD_EXIT=' in line for line in lines):
                print(role, [line for line in lines if line.startswith(('Files=','Result: ','LC24_PJD_EXIT='))], flush=True)
                sys.exit(0 if 'LC24_PJD_EXIT=0' in lines and any(line.startswith('Files=6, Tests=540,') for line in lines) else 1)
            if any('Kernel panic' in line or 'LC24_MOUNT_FAILED' in line for line in lines) or p.poll() is not None: sys.exit(2)
            time.sleep(.5)
        sys.exit(124)
    finally:
        p.terminate()
        try: p.wait(timeout=5)
        except subprocess.TimeoutExpired: p.kill(); p.wait()
