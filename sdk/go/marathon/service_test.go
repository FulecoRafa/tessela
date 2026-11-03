package marathon

import (
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

// A short folder: a socket's path has little room, and t.TempDir has a long name.
func shortDir(t *testing.T) string {
	dir, err := os.MkdirTemp("", "m")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	return dir
}

func TestALiveSocketIsLeftAlone(t *testing.T) {
	path := filepath.Join(shortDir(t), "s.sock")
	ln, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	err = clearSocket(path)
	if err == nil || !strings.Contains(err.Error(), "served by another process") {
		t.Fatalf("said: %v", err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatal("it was taken away")
	}
}

func TestOneNobodyAnswersOnIsCleared(t *testing.T) {
	path := filepath.Join(shortDir(t), "s.sock")
	ln, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	ln.(*net.UnixListener).SetUnlinkOnClose(false)
	ln.Close()
	if err := clearSocket(path); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatal("it is still there")
	}
}

func TestNothingThereIsFine(t *testing.T) {
	if err := clearSocket(filepath.Join(shortDir(t), "s.sock")); err != nil {
		t.Fatal(err)
	}
}

func TestEndingDoesNotTakeAwayOneThatReplacedIt(t *testing.T) {
	t.Setenv("MARATHON_SERVICES_DIR", shortDir(t))
	path := SocketPath("s")
	done := make(chan error, 1)
	go func() { done <- New("s").Serve() }()
	deadline := time.Now().Add(10 * time.Second)
	for {
		if conn, err := net.Dial("unix", path); err == nil {
			conn.Close()
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("it never served")
		}
		time.Sleep(10 * time.Millisecond)
	}
	os.Remove(path)
	newer, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer newer.Close()
	syscall.Kill(os.Getpid(), syscall.SIGTERM)
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatal("the newer one was taken away")
	}
}
