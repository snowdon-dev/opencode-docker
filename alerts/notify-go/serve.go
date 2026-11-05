package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
)

// serve watches the queue using inotify. It sends each pending message once
// per SSH connection. The file is removed only after its ACK arrives.
//
// serve holds an exclusive lock on the queue directory for its whole life,
// so a second consume listener fails immediately instead of double-delivering
// every notification to the desktop.
func serve(args []string) error {
	fs := flag.NewFlagSet("serve", flag.ContinueOnError)
	dirFlag := fs.String("queue", "", "queue directory")
	if err := fs.Parse(args); err != nil {
		return err
	}

	dir := *dirFlag
	if dir == "" {
		var err error
		dir, err = queueDir()
		if err != nil {
			return err
		}
	}
	if err := ensureQueue(dir); err != nil {
		return err
	}

	unlock, err := lockQueue(dir)
	if err != nil {
		return err
	}
	defer unlock()

	wake := make(chan struct{}, 1)
	watchErr := make(chan error, 1)
	stop, err := watchQueue(dir, wake, watchErr)
	if err != nil {
		return err
	}
	defer stop()

	return serveStream(dir, os.Stdin, os.Stdout, wake, watchErr, os.Stderr)
}

// watchQueue converts inotify activity in the queue directory into wakeups
// for serveStream's main loop. The returned stop removes the watch; after it
// runs, the inotify goroutine reports one final read error and exits.
func watchQueue(dir string, wake chan<- struct{}, watchErr chan<- error) (func(), error) {
	fd, err := syscall.InotifyInit1(syscall.IN_CLOEXEC)
	if err != nil {
		return nil, fmt.Errorf("inotify init: %w", err)
	}
	_, err = syscall.InotifyAddWatch(
		fd,
		dir,
		syscall.IN_CREATE|syscall.IN_MOVED_TO|syscall.IN_CLOSE_WRITE|
			syscall.IN_DELETE_SELF|syscall.IN_MOVE_SELF,
	)
	if err != nil {
		syscall.Close(fd)
		return nil, fmt.Errorf("watch queue: %w", err)
	}

	go func() {
		buf := make([]byte, 64*1024)
		for {
			_, readErr := syscall.Read(fd, buf)
			if readErr != nil {
				watchErr <- readErr
				return
			}
			select {
			case wake <- struct{}{}:
			default:
			}
		}
	}()

	return func() { syscall.Close(fd) }, nil
}

// serveStream is serve's testable core. It streams every queued message to
// out, rescans the queue on each wake, and deletes a queue file when its ACK
// arrives on in. It returns when in closes — the consumer disconnected —
// after processing the ACKs it already received.
func serveStream(dir string, in io.Reader, out io.Writer, wake <-chan struct{}, watchErr <-chan error, stderr io.Writer) error {
    // TODO: increase buffer or use non-blocking send to avoid ACK backpressure
    // stall under heavy load
	acks := make(chan Ack, 16) 
	ackErr := make(chan error, 1)
	go func() {
		scanner := bufio.NewScanner(in)
		scanner.Buffer(make([]byte, 4096), 1024*1024)
		for scanner.Scan() {
			var ack Ack
			if err := json.Unmarshal(scanner.Bytes(), &ack); err != nil {
				ackErr <- fmt.Errorf("invalid ACK: %w", err)
				return
			}
			acks <- ack
		}
		if err := scanner.Err(); err != nil {
			ackErr <- err
		} else {
			ackErr <- nil
		}
	}()

	encoder := json.NewEncoder(out)
	sent := make(map[string]bool)

	sendPending := func() error {
		entries, err := os.ReadDir(dir)
		if err != nil {
			return err
		}

		var paths []string
		for _, entry := range entries {
			if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".json") {
				paths = append(paths, filepath.Join(dir, entry.Name()))
			}
		}
		sort.Strings(paths)

		for _, path := range paths {
			var m Message
			data, err := os.ReadFile(path)
			if err != nil {
				if os.IsNotExist(err) {
					continue
				}
				return err
			}
			if err := json.Unmarshal(data, &m); err != nil {
				fmt.Fprintf(stderr, "Skipping invalid queue file %s: %v\n", path, err)
				continue
			}
			if m.Type == "" {
				// Queue file written before Type existed.
				m.Type = typeNotification
			}
			if m.Type != typeNotification && m.Type != typeClose {
				fmt.Fprintf(stderr, "Skipping queue file %s with unknown type %q\n", path, m.Type)
				continue
			}
			if m.ID == "" || sent[m.ID] {
				continue
			}
			if err := encoder.Encode(m); err != nil {
				return err
			}
			sent[m.ID] = true
		}
		return nil
	}

	// Watch is active before this first scan, so new arrivals during the
	// scan will also trigger another scan.
	if err := sendPending(); err != nil {
		return err
	}

	// handleAck removes the queue file of an acknowledged message. Used in
	// the main loop and again when draining on disconnect.
	handleAck := func(ack Ack) error {
		if ack.ID == "" {
			return nil
		}
		path := filepath.Join(dir, filepath.Base(ack.ID)+".json")
		if err := os.Remove(path); err != nil && !os.IsNotExist(err) {
			return fmt.Errorf("remove acknowledged notification: %w", err)
		}
		delete(sent, ack.ID)
		return nil
	}

	for {
		select {
		case ack := <-acks:
			if err := handleAck(ack); err != nil {
				return err
			}

		case err := <-ackErr:
			if err != nil {
				return fmt.Errorf("read ACK stream: %w", err)
			}
			// SSH stdin closed: the consumer has disconnected. Drain
			// ACKs it already sent so nothing it displayed is needlessly
			// redelivered on the next connection.
			for {
				select {
				case ack := <-acks:
					if err := handleAck(ack); err != nil {
						return err
					}
				default:
					return nil
				}
			}

		case err := <-watchErr:
			return fmt.Errorf("inotify: %w", err)

		case <-wake:
			if err := sendPending(); err != nil {
				return err
			}
		}
	}
}

// lockQueue takes an exclusive, non-blocking flock on a lock file in the
// queue directory. It enforces the one-consumer rule at the only shared
// resource all producers and consumers meet: the queue itself.
func lockQueue(dir string) (func(), error) {
	lockPath := filepath.Join(dir, ".serve.lock")
	f, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return nil, fmt.Errorf("open queue lock: %w", err)
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		f.Close()
		return nil, errors.New("another serve is already running for this queue directory; only one consume listener is supported")
	}
	return func() {
		syscall.Flock(int(f.Fd()), syscall.LOCK_UN)
		f.Close()
	}, nil
}
