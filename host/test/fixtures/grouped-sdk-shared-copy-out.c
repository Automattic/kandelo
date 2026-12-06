/* Kernel and host copy-outs into a MAP_SHARED anonymous mapping, before
 * fork, while the parent and child share private pages, and after the child
 * exits. An ordinary process copies out through the plain path. A grouped
 * process copies out through it before fork and after its child's shares are
 * released, and through the copy-on-write path in between. A shared page is
 * never marked copy-on-write, so on every path a copy-out into it must stay
 * visible to the other process instead of becoming a private copy, and a
 * copy-out into a private page must not reach the other process.
 *
 * Every hand-off between the processes is a syscall, so the probe holds for
 * an ordinary process, whose shared mappings converge at syscall
 * boundaries, and for a grouped one, whose stores are visible at once. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#define P 65536
#define CHECK(e) do { if (!(e)) { fprintf(stderr,"FAIL line=%d errno=%d: %s\n",__LINE__,errno,#e);return 1; } } while(0)
/* Copy `text` into `to` through a pipe read, a kernel copy-out. */
static int pipe_copy_out(unsigned char *to,const char *text) {
 int data[2];size_t n=strlen(text);
 CHECK(pipe(data)==0);CHECK(write(data[1],text,n)==(ssize_t)n);
 CHECK(read(data[0],to,n)==(ssize_t)n && memcmp(to,text,n)==0);
 CHECK(close(data[0])==0 && close(data[1])==0);
 return 0;
}
int main(void) {
 unsigned char *shared=mmap(NULL,2*P,PROT_READ|PROT_WRITE,MAP_SHARED|MAP_ANONYMOUS,-1,0);CHECK(shared!=MAP_FAILED);
 unsigned char *private=mmap(NULL,P,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);CHECK(private!=MAP_FAILED);
 memset(private,0x5a,256);
 if(pipe_copy_out(shared+8,"before")) return 1;
 int to_child[2],to_parent[2];CHECK(pipe(to_child)==0 && pipe(to_parent)==0);
 pid_t child=fork();CHECK(child>=0);
 if(child==0) {
  char go;CHECK(read(to_child[0],&go,1)==1 && go=='g');
  CHECK(memcmp(shared+8,"before",6)==0);
  CHECK(memcmp(shared+32,"parent",6)==0);
  struct stat *seen=(struct stat *)(shared+64);CHECK(S_ISFIFO(seen->st_mode));
  for(int i=0;i<256;i++) CHECK(private[i]==0x5a);
  if(pipe_copy_out(shared+P+8,"child")) return 1;
  CHECK(fstat(to_parent[1],(struct stat *)(shared+P+64))==0);
  if(pipe_copy_out(private+8,"mine")) return 1;
  CHECK(write(to_parent[1],"c",1)==1);
  _exit(23);
 }
 /* The parent now shares its private pages with the child. */
 if(pipe_copy_out(shared+32,"parent")) return 1;
 CHECK(fstat(to_child[0],(struct stat *)(shared+64))==0);
 if(pipe_copy_out(private+128,"secret")) return 1;
 CHECK(getrandom(private+192,16,0)==16);
 CHECK(write(to_child[1],"g",1)==1);
 char done;CHECK(read(to_parent[0],&done,1)==1 && done=='c');
 CHECK(memcmp(shared+P+8,"child",5)==0);
 struct stat *theirs=(struct stat *)(shared+P+64);CHECK(S_ISFIFO(theirs->st_mode));
 CHECK(private[8]==0x5a && private[11]==0x5a);
 int status=0;CHECK(waitpid(child,&status,0)==child);
 CHECK(WIFEXITED(status) && WEXITSTATUS(status)==23);
 if(pipe_copy_out(shared+P+128,"after")) return 1;
 CHECK(memcmp(shared+P+8,"child",5)==0 && memcmp(shared+32,"parent",6)==0);
 CHECK(munmap(shared,2*P)==0 && munmap(private,P)==0);
 puts("grouped-sdk-shared-copy-out PASS");
 return 0;
}
