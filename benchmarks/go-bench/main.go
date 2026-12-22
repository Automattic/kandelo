// Command go-bench measures the paths a Go program's syscalls take through
// Kandelo, and the runtime work that depends on them. It prints one key=value
// line per metric for benchmarks/suites/go-runtime.ts and the browser page.
//
// WHY Go: the Go runtime issues these calls itself, without libc, so only a
// Go program reaches them.
//
// With the argument "start" it exits at once; the harness times that.
package main

import (
	"fmt"
	"io"
	"os"
	"runtime"
	"sync"
	"time"
	_ "unsafe" // for go:linkname
)

// usleep is the runtime's short sleep: its scheduler, garbage collector and
// lock slow paths call it, and no public API does. The build passes
// -ldflags=-checklinkname=0 to allow this reference.
//
//go:linkname usleep runtime.usleep
func usleep(usec uint32)

func check(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

// perOp reports the mean time of n calls of f, in microseconds.
func perOp(name string, n int, f func()) { report(name, n, time.Microsecond, f) }

// perOpMs is perOp in milliseconds.
func perOpMs(name string, n int, f func()) { report(name, n, time.Millisecond, f) }

func report(name string, n int, unit time.Duration, f func()) {
	for range n/10 + 1 {
		f() // warm up
	}
	start := time.Now()
	for range n {
		f()
	}
	fmt.Printf("%s=%.4f\n", name, float64(time.Since(start))/float64(unit)/float64(n))
}

// warmChannel runs f, which reaches the kernel Worker, so that the engine has
// compiled that Worker's request path. WHY: the first requests, a thousand or
// more, cost about twice as much as later ones. Without this, a change that
// takes an earlier phase's calls off the channel makes f look slower.
func warmChannel(calls int, f func()) {
	for range calls {
		f()
	}
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "start" {
		return
	}
	clocks()
	files()
	sleeps()
	goroutines()
	collect()
}

var sink time.Time

func clocks() {
	perOp("go_time_now_us", 5000, func() { sink = time.Now() })
}

func files() {
	const path = "/tmp/go-bench"
	file, err := os.Create(path)
	check(err)
	block := make([]byte, 4096)
	perOp("go_fstat_us", 3000, func() {
		_, err := file.Stat()
		check(err)
	})
	statPath := func() {
		_, err := os.Stat(path)
		check(err)
	}
	warmChannel(10000, statPath)
	perOp("go_stat_path_us", 1000, statPath)
	perOp("go_write_4k_us", 1000, func() {
		_, err := file.WriteAt(block, 0)
		check(err)
	})
	perOp("go_read_4k_us", 1000, func() {
		_, err := file.ReadAt(block, 0)
		check(err)
	})
	check(file.Close())
	check(os.Remove(path))
}

// Each reports how long the sleep took, the requested time included.
func sleeps() {
	perOp("go_usleep_20us_us", 500, func() { usleep(20) })
	perOp("go_usleep_1000us_us", 100, func() { usleep(1000) })
	perOp("go_time_sleep_1ms_us", 100, func() { time.Sleep(time.Millisecond) })
}

func goroutines() {
	// Scheduling on one thread makes no syscall: a control.
	runtime.GOMAXPROCS(1)
	perOp("go_chan_round_trip_us", 5000, channelRoundTrip())
	roundTrip := pipeRoundTrip()
	warmChannel(3000, roundTrip)
	perOp("go_pipe_round_trip_us", 1000, roundTrip)

	// Two threads that contend make the runtime park, wake and usleep.
	runtime.GOMAXPROCS(2)
	perOpMs("go_mutex_contended_ms", 5, func() {
		var mutex sync.Mutex
		var group sync.WaitGroup
		total := 0
		for range 4 {
			group.Go(func() {
				for i := range 5000 {
					mutex.Lock()
					total += i & 1
					mutex.Unlock()
					if i%100 == 0 {
						runtime.Gosched()
					}
				}
			})
		}
		group.Wait()
		if total != 4*2500 {
			check(fmt.Errorf("lost an update: %d", total))
		}
	})
}

func channelRoundTrip() func() {
	ping, pong := make(chan int), make(chan int)
	go func() {
		for v := range ping {
			pong <- v
		}
	}()
	return func() {
		ping <- 1
		<-pong
	}
}

func pipeRoundTrip() func() {
	pingRead, pingWrite, err := os.Pipe()
	check(err)
	pongRead, pongWrite, err := os.Pipe()
	check(err)
	go func() {
		var b [1]byte
		for {
			if _, err := io.ReadFull(pingRead, b[:]); err != nil {
				return
			}
			_, err := pongWrite.Write(b[:])
			check(err)
		}
	}()
	var b [1]byte
	return func() {
		_, err := pingWrite.Write(b[:])
		check(err)
		_, err = io.ReadFull(pongRead, b[:])
		check(err)
	}
}

type node struct {
	next *node
	_    [48]byte
}

var heap *node

// A collection on two threads stops and restarts the world, which waits with
// usleep when a goroutine is slow to stop.
func collect() {
	for range 50000 {
		heap = &node{next: heap}
	}
	perOpMs("go_gc_ms", 10, runtime.GC)
}
