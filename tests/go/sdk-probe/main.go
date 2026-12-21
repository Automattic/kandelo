package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strconv"
	"sync/atomic"
	"syscall"
	"time"
)

const payload = "hello from Kandelo"

var initializedWord uint32 = 0x71b3de42

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func checkRuntime() {
	out := make(chan []byte)
	go func() {
		// Retire a locked runtime thread when the goroutine returns.
		runtime.LockOSThread()
		b := make([]byte, 2<<20)
		copy(b, payload)
		out <- b
	}()
	b := <-out
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	runtime.GC()
	runtime.ReadMemStats(&after)
	if after.NumGC <= before.NumGC || string(b[:len(payload)]) != payload {
		panic("GC did not complete with the live goroutine result intact")
	}
}

func checkThreadInitialization() {
	const changed = 0x8437a12c
	const threads = 8
	atomic.StoreUint32(&initializedWord, changed)
	// Start more runtime threads than the slot limit across several rounds.
	// Returning while locked retires each worker so its slot can be reused.
	for range 5 {
		ready := make(chan struct{}, threads)
		release := make(chan struct{})
		done := make(chan struct{}, threads)
		for range threads {
			go func() {
				runtime.LockOSThread()
				ready <- struct{}{}
				<-release
				done <- struct{}{}
			}()
		}
		for range threads {
			<-ready
		}
		runtime.GC()
		if atomic.LoadUint32(&initializedWord) != changed {
			panic("thread startup reset initialized process data")
		}
		close(release)
		for range threads {
			<-done
		}
	}
}

func checkParallelism(want int) {
	if got := runtime.GOMAXPROCS(0); got != want {
		panic(fmt.Sprintf("GOMAXPROCS = %d, want %d", got, want))
	}
	if want == 1 {
		return
	}
	var arrived atomic.Int32
	ready := make(chan struct{}, want)
	release := make(chan struct{})
	done := make(chan struct{}, want)
	for range want {
		go func() {
			runtime.LockOSThread()
			waitForProcessors(&arrived, int32(want))
			ready <- struct{}{}
			<-release
			runtime.UnlockOSThread()
			done <- struct{}{}
		}()
	}
	for range want {
		<-ready
	}
	if got := runtime.GOMAXPROCS(1); got != want {
		panic("could not resize the running scheduler")
	}
	if got := runtime.GOMAXPROCS(want); got != 1 {
		panic("could not restore the running scheduler")
	}
	close(release)
	for range want {
		<-done
	}
}

// The participants must each run with their own P because this loop
// cannot yield. The test host bounds the wait if a participant stalls.
//
//go:nosplit
//go:noinline
func waitForProcessors(arrived *atomic.Int32, want int32) {
	arrived.Add(1)
	for arrived.Load() != want {
	}
}

//go:noinline
func spinWithoutCalls() {
	for {
	}
}

func checkLoopPreemption() {
	runtime.GOMAXPROCS(1)
	ready := make(chan struct{})
	go func() {
		close(ready)
		spinWithoutCalls()
	}()
	<-ready
	<-time.After(20 * time.Millisecond)
	runtime.GC()
}

func checkFiles() {
	dir, err := os.MkdirTemp("/tmp", "go-sdk-")
	must(err)
	defer os.RemoveAll(dir)
	from := filepath.Join(dir, "from")
	to := filepath.Join(dir, "to")
	must(os.WriteFile(from, []byte(payload), 0600))
	must(os.Rename(from, to))
	data, err := os.ReadFile(to)
	must(err)
	if string(data) != payload {
		panic("file contents changed")
	}
}

func checkTCP() {
	listener, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	must(err)
	defer listener.Close()
	must(listener.SetDeadline(time.Now().Add(5 * time.Second)))
	done := make(chan error, 1)
	go func() {
		conn, err := listener.AcceptTCP()
		if err == nil {
			_, err = io.WriteString(conn, payload)
			conn.Close()
		}
		done <- err
	}()
	conn, err := net.DialTimeout("tcp4", listener.Addr().String(), 5*time.Second)
	must(err)
	defer conn.Close()
	must(conn.SetReadDeadline(time.Now().Add(5 * time.Second)))
	buf := make([]byte, len(payload))
	_, err = io.ReadFull(conn, buf)
	must(err)
	must(<-done)
	if string(buf) != payload {
		panic("loopback payload mismatch")
	}
}

func checkSubprocess() {
	self, err := os.Executable()
	must(err)
	out, err := exec.Command(self, "--child").Output()
	var status *exec.ExitError
	if !errors.As(err, &status) || status.ExitCode() != 23 || string(out) != "child\n" {
		panic(fmt.Sprintf("subprocess output %q, status %v", out, err))
	}
}

func checkShutdown() {
	termination := make(chan os.Signal, 1)
	signal.Notify(termination, syscall.SIGTERM)
	defer signal.Stop(termination)
	must(syscall.Kill(os.Getpid(), syscall.SIGTERM))
	select {
	case <-termination:
	case <-time.After(5 * time.Second):
		panic("timed out waiting for SIGTERM")
	}
}

// Kandelo syscall numbers from crates/shared/src/lib.rs. Package syscall
// does not export them, as on js/wasm and wasip1.
const (
	sysClose  = 2
	sysGetpid = 28
	sysGettid = 202
	sysTkill  = 204
)

// checkSignalRestart interrupts a thread blocked in read(2) with a caught
// signal. The runtime installs its handlers with SA_RESTART, as on other
// Unix systems, so the read continues and returns the data written after
// the handler ran instead of EINTR.
func checkSignalRestart() {
	caught := make(chan os.Signal, 1)
	signal.Notify(caught, syscall.SIGUSR1)
	defer signal.Stop(caught)
	var pipe [2]int
	must(syscall.Pipe(pipe[:]))
	defer syscall.Close(pipe[0])
	defer syscall.Close(pipe[1])

	reader := make(chan uintptr, 1)
	result := make(chan error, 1)
	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		tid, _, _ := syscall.RawSyscall(sysGettid, 0, 0, 0)
		reader <- tid
		buf := make([]byte, len(payload))
		n, err := syscall.Read(pipe[0], buf)
		if err == nil && string(buf[:n]) != payload {
			err = fmt.Errorf("read %q", buf[:n])
		}
		result <- err
	}()
	tid := <-reader
	// Give the reader time to block in the kernel before interrupting it.
	time.Sleep(200 * time.Millisecond)
	if _, _, errno := syscall.RawSyscall(sysTkill, tid, uintptr(syscall.SIGUSR1), 0); errno != 0 {
		panic(fmt.Sprintf("tkill(%d, SIGUSR1): %v", tid, errno))
	}
	select {
	case <-caught:
	case err := <-result:
		panic(fmt.Sprintf("read ended before the handler ran: %v", err))
	case <-time.After(5 * time.Second):
		panic("timed out waiting for SIGUSR1")
	}
	_, err := syscall.Write(pipe[1], []byte(payload))
	must(err)
	select {
	case err := <-result:
		if err != nil {
			panic(fmt.Sprintf("read interrupted by an SA_RESTART handler: %v", err))
		}
	case <-time.After(5 * time.Second):
		panic("timed out waiting for the restarted read")
	}
}

func checkSyscalls() {
	r1, _, errno := syscall.Syscall(sysGetpid, 0, 0, 0)
	if errno != 0 || int(r1) != os.Getpid() {
		panic(fmt.Sprintf("Syscall(getpid) = %d, %v; want %d", r1, errno, os.Getpid()))
	}
	if _, _, errno := syscall.RawSyscall(sysClose, ^uintptr(0), 0, 0); errno != syscall.EBADF {
		panic(fmt.Sprintf("RawSyscall(close, -1) errno = %v, want EBADF", errno))
	}
	if got := syscall.EHOSTDOWN.Error(); got != "host is down" {
		panic(fmt.Sprintf("EHOSTDOWN text = %q", got))
	}

	var limit syscall.Rlimit
	must(syscall.Getrlimit(syscall.RLIMIT_NOFILE, &limit))
	lowered := limit
	lowered.Cur = 64
	must(syscall.Setrlimit(syscall.RLIMIT_NOFILE, &lowered))
	var got syscall.Rlimit
	must(syscall.Getrlimit(syscall.RLIMIT_NOFILE, &got))
	must(syscall.Setrlimit(syscall.RLIMIT_NOFILE, &limit))
	if got.Cur != 64 || got.Max != limit.Max {
		panic(fmt.Sprintf("RLIMIT_NOFILE after Setrlimit = %+v, want {64 %d}", got, limit.Max))
	}

	messages, err := syscall.ParseSocketControlMessage(syscall.UnixRights(3, 7))
	must(err)
	if len(messages) != 1 {
		panic(fmt.Sprintf("parsed %d control messages, want 1", len(messages)))
	}
	fds, err := syscall.ParseUnixRights(&messages[0])
	must(err)
	if len(fds) != 2 || fds[0] != 3 || fds[1] != 7 {
		panic(fmt.Sprintf("SCM_RIGHTS round trip = %v", fds))
	}
}

// checkExec replaces a child with a second image of this program, which
// exits as the --child mode does.
func checkExec() {
	self, err := os.Executable()
	must(err)
	out, err := exec.Command(self, "--exec").Output()
	var status *exec.ExitError
	if !errors.As(err, &status) || status.ExitCode() != 23 || string(out) != "child\n" {
		panic(fmt.Sprintf("exec output %q, status %v", out, err))
	}
}

// checkSystemRoots installs a CA at the path Kandelo's ca-certificates
// package uses and verifies a certificate against the system pool.
func checkSystemRoots() {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	must(err)
	template := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "Kandelo Go probe CA"},
		NotBefore:             time.Now().Add(-time.Hour),
		NotAfter:              time.Now().Add(time.Hour),
		IsCA:                  true,
		BasicConstraintsValid: true,
		KeyUsage:              x509.KeyUsageCertSign,
	}
	der, err := x509.CreateCertificate(rand.Reader, template, template, &key.PublicKey, key)
	must(err)
	must(os.MkdirAll("/etc/ssl/certs", 0755))
	bundle := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	must(os.WriteFile("/etc/ssl/certs/ca-certificates.crt", bundle, 0644))
	cert, err := x509.ParseCertificate(der)
	must(err)
	if _, err := cert.Verify(x509.VerifyOptions{}); err != nil {
		panic(fmt.Sprintf("system roots did not include the installed CA: %v", err))
	}
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "--child" {
		fmt.Println("child")
		os.Exit(23)
	}
	if len(os.Args) > 1 && os.Args[1] == "--exec" {
		self, err := os.Executable()
		must(err)
		must(syscall.Exec(self, []string{self, "--child"}, os.Environ()))
	}
	procs := 1
	if len(os.Args) > 1 {
		var err error
		procs, err = strconv.Atoi(os.Args[1])
		must(err)
	}
	if len(os.Args) > 2 {
		cpus, err := strconv.Atoi(os.Args[2])
		must(err)
		if got := runtime.NumCPU(); got != cpus {
			panic(fmt.Sprintf("NumCPU = %d, want %d", got, cpus))
		}
	}
	checkParallelism(procs)
	checkRuntime()
	checkThreadInitialization()
	fmt.Println("Go goroutines and GC OK")
	checkFiles()
	fmt.Println("Go file I/O OK")
	checkTCP()
	fmt.Println("Go loopback TCP OK")
	checkSubprocess()
	fmt.Println("Go subprocess OK")
	checkExec()
	fmt.Println("Go exec OK")
	checkSyscalls()
	fmt.Println("Go syscall package OK")
	checkSignalRestart()
	fmt.Println("Go SA_RESTART OK")
	checkSystemRoots()
	fmt.Println("Go system certificate roots OK")
	checkShutdown()
	fmt.Println("Go shutdown OK")
	checkLoopPreemption()
	fmt.Println("Go loop preemption OK")
}
