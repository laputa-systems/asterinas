// SPDX-License-Identifier: MPL-2.0
static long call6(long n,long a,long b,long c,long d,long e,long f) {
 register long r10 __asm__("r10")=d,r8 __asm__("r8")=e,r9 __asm__("r9")=f;
 long r; __asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory"); return r;
}
#define CALL(n,a,b,c,d,e,f) call6(n,(long)(a),(long)(b),(long)(c),(long)(d),(long)(e),(long)(f))
void _start(void) {
 long r=CALL(165,"devtmpfs","/dev","devtmpfs",0,0,0); if(r && r!=-16) goto fail;
 if(CALL(165,"/dev/vda","/mnt","xfs",0,0,0)) goto fail;
 long fd=CALL(2,"/mnt/extent-marker",65,0644,0,0,0),other=CALL(2,"/mnt/extent-spacer",65,0644,0,0,0);
 if(fd<0 || other<0) goto fail;
 static char data[4096]; data[0]=1;
 for(unsigned i=0;i<128;i++) {
  if(CALL(1,fd,data,sizeof(data),0,0,0)!=sizeof(data) || CALL(74,fd,0,0,0,0,0)) goto fail;
  if(CALL(1,other,data,sizeof(data),0,0,0)!=sizeof(data) || CALL(74,other,0,0,0,0,0)) goto fail;
 }
 int fds[2]; if(CALL(293,fds,0,0,0,0,0)) goto fail;
 long child=CALL(57,0,0,0,0,0,0); if(child<0) goto fail;
 if(child==0) {
  CALL(3,fds[0],0,0,0,0,0);
  CALL(1,fds[1],"!",1,0,0,0);
  for(unsigned i=0;i<256;i++) {
   if(CALL(1,other,data,sizeof(data),0,0,0)!=sizeof(data) || CALL(74,other,0,0,0,0,0)) break;
  }
  CALL(60,0,0,0,0,0,0);
 }
 CALL(3,fds[1],0,0,0,0,0); char ready;
 if(CALL(0,fds[0],&ready,1,0,0,0)!=1) goto fail;
 if(CALL(77,fd,0,0,0,0,0) || CALL(74,fd,0,0,0,0,0)) goto fail;
 CALL(62,child,9,0,0,0,0); CALL(61,child,0,0,0,0,0);
 if(CALL(1,1,"EFI_FORCE_READY\n",16,0,0,0)!=16) goto fail;
 CALL(169,0xfee1dead,672274793,0x4321fedc,0,0,0);
fail: CALL(1,1,"EFI_FORCE_FAILED\n",17,0,0,0); for(;;) CALL(34,0,0,0,0,0,0);
}
