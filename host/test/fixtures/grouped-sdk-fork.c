#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <poll.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#define P 65536
/* Bytes from offset 8 of each untouched page that the child checks. */
#define SPAN 320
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
/* Copy-outs the host writes, not the kernel: a syscall's staged outputs
 * (fstat, clock_gettime, pipe2), select's and pselect's fd sets, and the
 * zero fill of an anonymous MAP_FIXED mapping. An ordinary process takes
 * the plain write path and a forked grouped one the breaking path; both
 * must leave the child's bytes alone. */
static int host_copy_out_after_fork(unsigned char *untouched) {
 int data[2];CHECK(pipe(data)==0);CHECK(write(data[1],"y",1)==1);
 unsigned char *outputs=untouched+4*P+8;
 struct stat *st=(struct stat *)outputs;CHECK(fstat(data[0],st)==0 && S_ISFIFO(st->st_mode));
 struct timespec *now=(struct timespec *)(outputs+128);CHECK(clock_gettime(CLOCK_MONOTONIC,now)==0);
 int *fds=(int *)(outputs+160);CHECK(pipe2(fds,0)==0 && fds[0]>=0 && fds[1]>=0);
 CHECK(close(fds[0])==0 && close(fds[1])==0);
 fd_set *readable=(fd_set *)(untouched+5*P+8);
 FD_ZERO(readable);FD_SET(data[0],readable);
 struct timeval none={0,0};CHECK(select(data[0]+1,readable,NULL,NULL,&none)==1 && FD_ISSET(data[0],readable));
 fd_set *again=(fd_set *)(untouched+5*P+8+sizeof(fd_set));
 FD_ZERO(again);FD_SET(data[0],again);
 struct timespec zero={0,0};CHECK(pselect(data[0]+1,again,NULL,NULL,&zero,NULL)==1 && FD_ISSET(data[0],again));
 struct pollfd *watch=(struct pollfd *)(untouched+5*P+8+2*sizeof(fd_set));
 watch->fd=data[0];watch->events=POLLIN;watch->revents=0;
 CHECK(poll(watch,1,0)==1 && (watch->revents&POLLIN));
 int pair[2];CHECK(socketpair(AF_UNIX,SOCK_DGRAM,0,pair)==0);
 int *type=(int *)(outputs+176);socklen_t *type_len=(socklen_t *)(outputs+184);*type_len=sizeof(int);
 CHECK(getsockopt(pair[0],SOL_SOCKET,SO_TYPE,type,type_len)==0 && *type==SOCK_DGRAM);
 CHECK(send(pair[1],"d",1,0)==1);
 char *datagram=(char *)(outputs+192);struct sockaddr_un *from=(struct sockaddr_un *)(outputs+200);
 socklen_t *from_len=(socklen_t *)(outputs+312);*from_len=sizeof(struct sockaddr_un);
 CHECK(recvfrom(pair[0],datagram,1,0,(struct sockaddr *)from,from_len)==1 && *datagram=='d');
 CHECK(close(pair[0])==0 && close(pair[1])==0);
 CHECK(close(data[0])==0 && close(data[1])==0);
 unsigned char *fixed=mmap(untouched+6*P,P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS|MAP_FIXED,-1,0);
 CHECK(fixed==untouched+6*P);
 for(int i=0;i<SPAN;i++) CHECK(fixed[8+i]==0);
 return 0;
}
/* After the child is gone its shares are released, and a grouped parent
 * returns to the plain path. Copy-outs still land. */
static int copy_out_after_exit(unsigned char *page) {
 CHECK(getrandom(page+8,16,0)==16);
 int data[2];CHECK(pipe(data)==0);CHECK(write(data[1],"after",5)==5);
 CHECK(read(data[0],page+64,5)==5 && memcmp(page+64,"after",5)==0);
 struct stat *st=(struct stat *)(page+128);CHECK(fstat(data[0],st)==0 && S_ISFIFO(st->st_mode));
 CHECK(close(data[0])==0 && close(data[1])==0);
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
 unsigned char *untouched=mmap(NULL,8*P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);CHECK(untouched!=MAP_FAILED);
 for(int page=0;page<8;page++) memset(untouched+page*P,0x5a,8+SPAN);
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
  for(int page=0;page<7;page++) for(int i=0;i<SPAN;i++) CHECK(untouched[page*P+8+i]==0x5a);
  CHECK(close(pipefd[0])==0);
  puts("grouped-fork-child PASS");fflush(stdout);_exit(23);
 }
 CHECK(close(pipefd[0])==0);
 if(copy_out_after_fork(untouched)) return 1;
 if(host_copy_out_after_fork(untouched)) return 1;
 CHECK(write(pipefd[1],"q",1)==1);CHECK(close(pipefd[1])==0);
 int *status=(int *)(untouched+3*P+8);CHECK(waitpid(child,status,0)==child);CHECK(WIFEXITED(*status)&&WEXITSTATUS(*status)==23);
 if(copy_out_after_exit(untouched+7*P)) return 1;
 CHECK(identity==37 && heap[0]==11 && heap[192*1024-1]==44 && mapped[0]==99 && mapped[P]==77);
 CHECK(syscall(SYS_mprotect, mapped+P,P,PROT_READ|PROT_WRITE)==0);CHECK(munmap(mapped,2*P)==0);CHECK(munmap(untouched,8*P)==0);free((void*)heap);
 puts("grouped-sdk-fork PASS");return 0;
}
