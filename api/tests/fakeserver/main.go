// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// Command fakeserver stands in for the cache daemon that casfs gets missing
// objects from. It copies them from another cache directory.
//
// The file given with -behavior says how to answer the next request:
//
//	ok        do what was asked
//	notfound  say that there is no such object
//	fail      say that it could not be fetched
//	hang      never answer
//	slow      answer after half a second
//	split     send the answer one byte at a time
//	close     close the connection
//	garbage   send something that is not a message
//	stray     first answer a request that was never made
//	status N  report the error N when asked for the status, otherwise like ok
package main

import (
	"crypto/sha1"
	"encoding/binary"
	"encoding/hex"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	fetchBlob   = 0x01
	fetchTree   = 0x03
	fetchObject = 0x05
	newBlob     = 0x07
	newTree     = 0x08
	newObject   = 0x09
	fetchStat   = 0x0b
	notifyUse   = 0x0e
	fetchARI    = 0x17
	checkStatus = 0x1b

	success  = 0x01
	notFound = 0x02
	failed   = 0x03
)

var (
	socket   = flag.String("socket", "", "socket to listen on")
	cache    = flag.String("cache", "", "cache directory of the mount")
	from     = flag.String("from", "", "cache directory to copy objects from")
	behavior = flag.String("behavior", "", "file that says how to behave")
	logFile  = flag.String("log", "", "file to log messages to")
)

func object(dir, kind, hash, suffix string) string {
	return filepath.Join(dir, kind, hash[:3], hash[3:]+suffix)
}

// fetch copies an object into the cache of the mount.
func fetch(kind, hash, suffix string) bool {
	data, err := os.ReadFile(object(*from, kind, hash, suffix))
	if err != nil {
		return false
	}
	to := object(*cache, kind, hash, suffix)
	tmp := fmt.Sprintf("%s.%d", to, time.Now().UnixNano())
	if err := os.WriteFile(tmp, data, 0444); err != nil {
		log.Fatal(err)
	}
	if err := os.Rename(tmp, to); err != nil {
		log.Fatal(err)
	}
	return true
}

func size(kind, hash string) (uint64, bool) {
	info, err := os.Stat(object(*from, kind, hash, ""))
	if err != nil {
		return 0, false
	}
	return uint64(info.Size()), true
}

type conn struct {
	net.Conn
	mu sync.Mutex
}

func (c *conn) send(msg []byte, split bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if !split {
		c.Write(msg)
		return
	}
	for i := range msg {
		c.Write(msg[i : i+1])
		time.Sleep(2 * time.Millisecond)
	}
}

// answer handles a request, whose response has the next higher type.
func (c *conn) answer(kind byte, id []byte, do func() (byte, []byte)) {
	b, _ := os.ReadFile(*behavior)
	how := strings.Fields(string(b) + " ok")
	var result byte
	var extra []byte
	switch how[0] {
	case "notfound":
		result = notFound
	case "fail":
		result = failed
	case "hang", "close", "garbage":
	default:
		result, extra = do()
	}
	switch how[0] {
	case "hang":
		return
	case "slow":
		time.Sleep(500 * time.Millisecond)
	case "close":
		c.Close()
		return
	case "garbage":
		c.send([]byte("\xeeThis is not a message."), false)
		return
	case "stray":
		c.send([]byte{fetchBlob + 1, 0xef, 0xbe, 0xad, 0xde, success}, false)
	case "status":
		if n, err := strconv.Atoi(how[1]); err == nil && kind == checkStatus {
			extra = binary.LittleEndian.AppendUint32(nil, uint32(n))
		}
	}
	msg := append([]byte{kind + 1}, id...)
	msg = append(msg, result)
	c.send(append(msg, extra...), how[0] == "split")
}

func found(ok bool) byte {
	if ok {
		return success
	}
	return notFound
}

func (c *conn) serve(record func(string, ...any)) {
	defer c.Close()
	read := func(n int) []byte {
		buf := make([]byte, n)
		if _, err := io.ReadFull(c, buf); err != nil {
			return nil
		}
		return buf
	}
	for {
		kind := read(1)
		if kind == nil {
			return
		}
		switch k := kind[0]; k {
		case fetchBlob, fetchTree, fetchObject, fetchStat:
			buf := read(24)
			if buf == nil {
				return
			}
			hash := hex.EncodeToString(buf[4:])
			record("%02x %s", k, hash)
			go c.answer(k, buf[:4], func() (byte, []byte) {
				switch k {
				case fetchBlob:
					return found(fetch("blobs", hash, "")), nil
				case fetchTree:
					return found(fetch("objects", hash, "") && fetch("objects", hash, ".tree")), nil
				case fetchObject:
					return found(fetch("objects", hash, "") || fetch("blobs", hash, "")), nil
				}
				n, ok := size("objects", hash)
				t := byte(2)
				if !ok {
					n, ok = size("blobs", hash)
					t = 1
				}
				extra := binary.LittleEndian.AppendUint64(nil, n)
				extra = binary.LittleEndian.AppendUint32(extra, 0100444)
				return found(ok), append(extra, t)
			})
		case fetchARI:
			buf := read(6)
			if buf == nil {
				return
			}
			ari := read(int(binary.LittleEndian.Uint16(buf[4:])))
			if ari == nil {
				return
			}
			record("%02x %s", k, ari)
			hash := sha1.Sum(ari)
			go c.answer(k, buf[:4], func() (byte, []byte) {
				return found(fetch("aris", hex.EncodeToString(hash[:]), "")), nil
			})
		case checkStatus:
			id := read(4)
			if id == nil {
				return
			}
			go c.answer(k, id, func() (byte, []byte) { return success, make([]byte, 4) })
		case newBlob, newTree, newObject, notifyUse:
			hash := read(20)
			if hash == nil {
				return
			}
			record("%02x %x", k, hash)
		default:
			record("unknown message %02x", k)
			return
		}
	}
}

func main() {
	flag.Parse()
	out, err := os.OpenFile(*logFile, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0644)
	if err != nil {
		log.Fatal(err)
	}
	var mu sync.Mutex
	record := func(format string, args ...any) {
		mu.Lock()
		defer mu.Unlock()
		fmt.Fprintf(out, format+"\n", args...)
	}
	os.Remove(*socket)
	l, err := net.Listen("unix", *socket)
	if err != nil {
		log.Fatal(err)
	}
	for {
		c, err := l.Accept()
		if err != nil {
			log.Fatal(err)
		}
		record("connected")
		go (&conn{Conn: c}).serve(record)
	}
}
