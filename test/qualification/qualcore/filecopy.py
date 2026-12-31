import ctypes
import errno
import os
import shutil
import stat
import sys
import tempfile
from pathlib import Path
from typing import BinaryIO


_CLONE_UNAVAILABLE = {errno.EXDEV, errno.ENOTSUP, errno.ENOSYS, errno.EOPNOTSUPP}
_MIN_CLONE_SIZE = 1024 * 1024
_CLONE_NOOWNERCOPY = 2
_AT_FDCWD = -2
_ZEROES = bytes(64 * 1024)


def _can_clone(source: Path) -> bool:
    info = source.stat()
    return (sys.platform == "darwin" and stat.S_ISREG(info.st_mode)
            and info.st_size >= _MIN_CLONE_SIZE and not info.st_flags)


def _xattrs(path: Path) -> dict[bytes, bytes]:
    libc = ctypes.CDLL(None, use_errno=True)
    listxattr = libc.listxattr
    listxattr.argtypes = (ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int)
    listxattr.restype = ctypes.c_ssize_t
    getxattr = libc.getxattr
    getxattr.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32, ctypes.c_int)
    getxattr.restype = ctypes.c_ssize_t
    name = os.fsencode(path)
    length = listxattr(name, None, 0, 0)
    if length < 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(path))
    if length == 0:
        return {}
    names = ctypes.create_string_buffer(length)
    if listxattr(name, names, length, 0) != length:
        raise OSError("extended attributes changed while copying")
    attributes = {}
    for key in names.raw.rstrip(b"\0").split(b"\0"):
        size = getxattr(name, key, None, 0, 0, 0)
        if size < 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error), str(path))
        value = ctypes.create_string_buffer(size)
        if getxattr(name, key, value, size, 0, 0) != size:
            raise OSError("extended attribute changed while copying")
        attributes[key] = value.raw
    return attributes


def _same_xattrs(source: Path, destination: Path) -> bool:
    try:
        return _xattrs(source) == _xattrs(destination)
    except OSError:
        return False


def _clone(source: Path, destination: Path) -> None:
    source_fd = os.open(source, os.O_RDONLY | os.O_NONBLOCK)
    try:
        if not stat.S_ISREG(os.fstat(source_fd).st_mode):
            raise OSError(errno.EINVAL, "clone source is not a regular file", str(source))
        libc = ctypes.CDLL(None, use_errno=True)
        clonefile = libc.fclonefileat
        clonefile.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_char_p, ctypes.c_int)
        clonefile.restype = ctypes.c_int
        if clonefile(source_fd, _AT_FDCWD, os.fsencode(destination), _CLONE_NOOWNERCOPY) != 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error), str(source), None, str(destination))
    finally:
        os.close(source_fd)


def copy_sparse(source: BinaryIO, destination: BinaryIO) -> None:
    """Copies the rest of a stream to the start of a file and leaves holes for zeroes.

    A run copies its disk images several times for each crash state, and nearly
    all of such an image is zeroes.
    """
    while chunk := source.read(len(_ZEROES)):
        if chunk == _ZEROES[:len(chunk)]:
            destination.seek(len(chunk), os.SEEK_CUR)
        else:
            destination.write(chunk)
    destination.truncate()


def copy_file(source: Path, destination: Path) -> None:
    if not _can_clone(source):
        with source.open("rb") as contents, destination.open("wb") as copy:
            copy_sparse(contents, copy)
        return
    try:
        fd = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o666)
    except FileExistsError:
        shutil.copyfile(source, destination)
        return
    temporary: Path | None = None
    temporary_owned = False
    try:
        try:
            mode = stat.S_IMODE(os.fstat(fd).st_mode)
        finally:
            os.close(fd)
        temp_fd, temp_name = tempfile.mkstemp(prefix=".clone-", dir=destination.parent)
        temporary = Path(temp_name)
        temporary_owned = True
        os.close(temp_fd)
        temporary.unlink()
        temporary_owned = False
        try:
            _clone(source, temporary)
            temporary_owned = True
        except OSError as error:
            if error.errno not in _CLONE_UNAVAILABLE:
                raise
            shutil.copyfile(source, destination)
            return
        if getattr(temporary.stat(), "st_flags", 0) or not _same_xattrs(temporary, destination):
            shutil.copyfile(source, destination)
            return
        os.chmod(temporary, mode)
        os.utime(temporary, None)
        os.replace(temporary, destination)
        temporary_owned = False
    except BaseException as error:
        try:
            destination.unlink(missing_ok=True)
        except OSError as cleanup_error:
            error.add_note(f"copy cleanup failed: {cleanup_error}")
        raise
    finally:
        if temporary is not None and temporary_owned:
            failure = sys.exception()
            try:
                temporary.unlink(missing_ok=True)
            except OSError as cleanup_error:
                if failure is None:
                    raise
                failure.add_note(f"clone cleanup failed: {cleanup_error}")
