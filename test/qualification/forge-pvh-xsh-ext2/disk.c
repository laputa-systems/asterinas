#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static const char serial[]="xsh-clean-reboot";
static const char path[]="/persist";
static int bad(const char *what) { perror(what); return 1; }
static int line(const char *name, char *out, size_t size) {
    FILE *fp=fopen(name,"r");
    if (!fp) return 0;
    int ok=fgets(out,size,fp)!=NULL;
    fclose(fp);
    if (ok) out[strcspn(out,"\r\n")]='\0';
    return ok;
}
static int attach(int ro) {
    if (mount("sysfs","/sys","sysfs",0,NULL)<0 && errno!=EBUSY) return bad("mount sysfs");
    const char *roots[]={"/sys/block","/sys/class/block"};
    const char *root=NULL;
    DIR *d=NULL;
    for(size_t i=0;i<2 && !d;i++) if ((d=opendir(roots[i]))) root=roots[i];
    if (!d) return bad("open block sysfs");
    char label[128], node[128], f[512], mode[128];
    unsigned major=0,minor=0; int seen=0;
    for(struct dirent *e;(e=readdir(d));) {
        if (e->d_name[0]=='.') continue;
        snprintf(f,sizeof(f),"%s/%s/serial",root,e->d_name);
        if (!(line(f,label,sizeof(label)) && !strcmp(label,serial))) {
            snprintf(f,sizeof(f),"%s/%s/device/serial",root,e->d_name);
            if (!(line(f,label,sizeof(label)) && !strcmp(label,serial))) continue;
        }
        if (++seen!=1 || snprintf(node,sizeof(node),"/dev/%s",e->d_name)>=(int)sizeof(node)) { closedir(d); errno=EINVAL; return bad("scratch disk identity"); }
        snprintf(f,sizeof(f),"%s/%s/dev",root,e->d_name);
        if (!line(f,label,sizeof(label)) || sscanf(label,"%u:%u",&major,&minor)!=2) { closedir(d); errno=EINVAL; return bad("scratch disk number"); }
        snprintf(f,sizeof(f),"%s/%s/queue/write_cache",root,e->d_name);
        if (!line(f,mode,sizeof(mode)) || strcmp(mode,"write through")) { closedir(d); errno=EINVAL; return bad("scratch disk cache mode"); }
    }
    closedir(d);
    if (seen!=1) { errno=ENODEV; return bad("scratch disk serial not found"); }
    dev_t want=makedev(major,minor);
    struct stat st;
    if (mknod(node,S_IFBLK|0600,want)<0 && errno!=EEXIST) return bad("mknod scratch disk");
    if (stat(node,&st)<0 || !S_ISBLK(st.st_mode) || st.st_rdev!=want) { errno=EINVAL; return bad("scratch node identity"); }
    if (mount(node,path,"ext2",ro?MS_RDONLY:0,NULL)<0) return bad("mount ext2 scratch disk");
    puts(ro?"ASTER_XSH_EXT2_MOUNT_RO":"ASTER_XSH_EXT2_MOUNT_RW");
    return 0;
}
int main(int argc,char **argv) {
    if (argc!=2) return 2;
    if (!strcmp(argv[1],"mount-rw")) return attach(0);
    if (!strcmp(argv[1],"mount-ro")) return attach(1);
    if (!strcmp(argv[1],"unmount")) {
        if (umount(path)<0) return bad("unmount ext2");
        puts("ASTER_XSH_EXT2_UNMOUNT_OK");
        return 0;
    }
    if (!strcmp(argv[1],"poweroff")) {
        puts("ASTER_XSH_EXT2_POWER_OFF_REQUEST");
        fflush(stdout);
        return bad(reboot(RB_POWER_OFF)==0 ? "poweroff returned unexpectedly" : "poweroff");
    }
    return 2;
}
