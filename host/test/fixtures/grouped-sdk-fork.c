#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>
#define P 65536
#define CHECK(e) do { if (!(e)) { fprintf(stderr,"FAIL line=%d errno=%d: %s\n",__LINE__,errno,#e);return 1; } } while(0)
static volatile int identity=37;
/* Kernel copy-outs into pages neither process stores to after fork. A
 * grouped fork aliases them copy-on-write, so the kernel must break each
 * one before it writes, and the other process must keep its bytes. */
static int copy_out_after_fork(unsigned char *untouched) {
 CHECK(getrandom(untouched+8,16,0)==16);
 int data[2];CHECK(pipe(data)==0);CHECK(write(data[1],"z",1)==1);
 int ep=epoll_create1(0);CHECK(ep>=0);
 struct epoll_event ev={.events=EPOLLIN,.data.u64=0x1234};CHECK(epoll_ctl(ep,EPOLL_CTL_ADD,data[0],&ev)==0);
 struct epoll_event *ready=(struct epoll_event *)(untouched+P+8);
 CHECK(epoll_wait(ep,ready,1,0)==1 && ready->events==EPOLLIN && ready->data.u64==0x1234);
 struct iovec iov={untouched+2*P+8,1};CHECK(readv(data[0],&iov,1)==1 && untouched[2*P+8]=='z');
 CHECK(close(ep)==0 && close(data[0])==0 && close(data[1])==0);
 return 0;
}
/* Exercise the grouped kernel syscall directly. The SDK has no public
 * mprotect() that accepts restrictive protection requests. */
int main(int argc,char **argv) {
 int grouped=argc>1 && strcmp(argv[1],"grouped")==0;
 volatile unsigned char *heap=malloc(192*1024); CHECK(heap);
 heap[0]=11;heap[192*1024-1]=44;
 unsigned char *mapped=mmap(NULL,2*P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);CHECK(mapped!=MAP_FAILED);
 mapped[0]=99;mapped[P]=77;CHECK(syscall(SYS_mprotect, mapped+P,P,PROT_READ)==0);
 unsigned char *untouched=mmap(NULL,4*P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);CHECK(untouched!=MAP_FAILED);
 for(int page=0;page<4;page++) memset(untouched+page*P,0x5a,64);
 int pipefd[2];CHECK(pipe(pipefd)==0);
 pid_t child=fork();CHECK(child>=0);
 if(child==0) {
  CHECK(identity==37 && heap[0]==11 && heap[192*1024-1]==44 && mapped[0]==99 && mapped[P]==77);
  CHECK(close(pipefd[1])==0);
  errno=0;ssize_t n=read(pipefd[0],mapped+P,1);
  if(grouped) CHECK(n==-1 && errno==EFAULT); else CHECK(n==1);
  CHECK(syscall(SYS_mprotect, mapped+P,P,PROT_READ|PROT_WRITE)==0);
  if(grouped) CHECK(read(pipefd[0],mapped+P,1)==1);
  CHECK(mapped[P]=='q');identity=42;heap[0]=22;mapped[0]=55;
  /* The parent copied out into these pages before it wrote 'q'. */
  for(int page=0;page<4;page++) CHECK(untouched[page*P+8]==0x5a && untouched[page*P+23]==0x5a);
  CHECK(close(pipefd[0])==0);
  puts("grouped-fork-child PASS");fflush(stdout);_exit(23);
 }
 CHECK(close(pipefd[0])==0);
 if(copy_out_after_fork(untouched)) return 1;
 CHECK(write(pipefd[1],"q",1)==1);CHECK(close(pipefd[1])==0);
 int *status=(int *)(untouched+3*P+8);CHECK(waitpid(child,status,0)==child);CHECK(WIFEXITED(*status)&&WEXITSTATUS(*status)==23);
 CHECK(identity==37 && heap[0]==11 && heap[192*1024-1]==44 && mapped[0]==99 && mapped[P]==77);
 CHECK(syscall(SYS_mprotect, mapped+P,P,PROT_READ|PROT_WRITE)==0);CHECK(munmap(mapped,2*P)==0);CHECK(munmap(untouched,4*P)==0);free((void*)heap);
 puts("grouped-sdk-fork PASS");return 0;
}
