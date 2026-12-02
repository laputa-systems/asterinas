// SPDX-License-Identifier: MPL-2.0
static long call6(long n,long a,long b,long c,long d,long e,long f) {
 register long r10 __asm__("r10")=d,r8 __asm__("r8")=e,r9 __asm__("r9")=f;
 long r; __asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory"); return r;
}
#define CALL(n,a,b,c,d,e,f) call6(n,(long)(a),(long)(b),(long)(c),(long)(d),(long)(e),(long)(f))
void _start(void) {
 long r=CALL(165,"devtmpfs","/dev","devtmpfs",0,0,0); if(r && r!=-16) goto fail;
 if(CALL(165,"/dev/vda","/mnt","xfs",0,0,0)) goto fail;
 long fd=CALL(2,"/mnt/attr-marker",65,0644,0,0,0); if(fd<0) goto fail;
 char name[]="user.entry000"; char value[192];
 for(unsigned i=0;i<sizeof(value);i++) value[i]=(char)('a'+i%26);
 for(unsigned i=0;i<48;i++) {
  name[10]=(char)('0'+i/100);name[11]=(char)('0'+(i/10)%10);name[12]=(char)('0'+i%10);
  value[0]=(char)i;
  if(CALL(190,fd,name,value,sizeof(value),0,0)) goto fail;
 }
 if(CALL(74,fd,0,0,0,0,0)) goto fail;
 if(CALL(1,1,"ATTR_READY\n",11,0,0,0)!=11) goto fail;
 CALL(169,0xfee1dead,672274793,0x4321fedc,0,0,0);
fail: CALL(1,1,"ATTR_FAILED\n",12,0,0,0); for(;;) CALL(34,0,0,0,0,0,0);
}
