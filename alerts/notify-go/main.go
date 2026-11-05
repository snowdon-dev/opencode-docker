package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}

	var err error
	switch os.Args[1] {
	case "enqueue":
		err = enqueue(os.Args[2:])
	case "close":
		err = closeNotifications(os.Args[2:])
	case "serve":
		err = serve(os.Args[2:])
	case "consume":
		err = consume(os.Args[2:])
	case "help", "-h", "--help":
		usage()
	default:
		usage()
		err = fmt.Errorf("unknown command: %s", os.Args[1])
	}

	if err != nil {
		fmt.Fprintln(os.Stderr, "opencode-notify:", err)
		os.Exit(1)
	}
}

func usage() {
	os.Stdout.WriteString(`Usage:
  opencode-notify enqueue [-session ID] TITLE MESSAGE
  opencode-notify close -session ID
  opencode-notify serve [-queue DIR]
  opencode-notify consume -host HOST [-remote-bin PATH] [-queue DIR]
                          [-player CMD] [-sound FILE] [-notify-send PATH]
                          [-busctl PATH]

Commands:
  enqueue   Add a notification to the durable queue.
  close     Remove queued notifications for a session and tell the consumer
            to close the ones it already displayed.
  serve     Stream queued notifications over stdin/stdout.
  consume   Connect to the remote serve command over SSH.

Enqueue and close flags:
  -session ID    OpenCode session the notification belongs to. Lets close
                 dismiss the notifications of that session.
  -session-title TEXT
                 Title of that session, shown on screen. Display only:
                 enqueue cannot look up OpenCode sessions, so the caller
                 passes the title it resolved.

Consume flags:
  -player CMD      Local sound player command, e.g. paplay, mpv or aplay.
                   Words are split on spaces and the sound file is appended
                   as the last argument (default: ` + defaultPlayer + `).
  -sound FILE      Sound file played with -player on each notification.
                   An empty value disables the sound
                   (default: ` + defaultSoundFile + `).

Environment:
  OPENCODE_NOTIFY_QUEUE  Queue directory (default: ~/.local/state/opencode-notify/pending)
`)
}

// TODO: if consume is ran per terminal, it breaks the one consumer. Does it
// simply close. allowing mutliple terminals and just assuming that other
// terminals will always say open. For example the app breaks if one open, then
// another open (with the consume not ran), then the first one closes. Now the
// terminal s running but there is no active consume

