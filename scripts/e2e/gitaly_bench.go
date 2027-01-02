// Loopback Smart HTTP transport for a disposable Gitaly v19 benchmark repository.
// Build from the Gitaly checkout's Go module. The fixture supplies the GitLab hook replies.
package main

import (
	"compress/gzip"
	"context"
	"io"
	"log"
	"log/slog"
	"net"
	"net/http"
	"os"
	"time"

	"gitlab.com/gitlab-org/gitaly/v19/client"
	pb "gitlab.com/gitlab-org/gitaly/v19/proto/go/gitalypb"
)

// Only the benchmark's GitLab callbacks are simulated. Git, hooks and storage
// run in the local Gitaly process against a new, disposable bare repository.
func receive(service pb.SmartHTTPServiceClient, repo *pb.Repository, w http.ResponseWriter, r *http.Request) error {
	stream, err := service.PostReceivePack(r.Context())
	if err != nil {
		return err
	}
	first := &pb.PostReceivePackRequest{Repository: repo, GitProtocol: r.Header.Get("Git-Protocol"), GlId: "user-1", GlUsername: "alice", GlRepository: repo.GlRepository}
	if err := stream.Send(first); err != nil {
		return err
	}
	// A large push may get progress packets while the pack is arriving.
	sent := make(chan error, 1)
	go func() {
		buf := make([]byte, 64*1024)
		for {
			n, err := r.Body.Read(buf)
			if n != 0 {
				if e := stream.Send(&pb.PostReceivePackRequest{Data: buf[:n]}); e != nil {
					sent <- e
					return
				}
			}
			if err != nil {
				if err == io.EOF {
					err = stream.CloseSend()
				}
				sent <- err
				return
			}
		}
	}()
	for {
		part, err := stream.Recv()
		if err == io.EOF {
			return <-sent
		}
		if err != nil {
			return err
		}
		if _, err = w.Write(part.Data); err != nil {
			return err
		}
	}
}

func main() {
	if len(os.Args) != 3 {
		log.Fatal("usage: gitaly-bench SOCKET PORT")
	}
	registry := client.NewSidechannelRegistryWithSlog(slog.Default())
	conn, err := client.DialSidechannel(context.Background(), "unix:"+os.Args[1], registry)
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	service := pb.NewSmartHTTPServiceClient(conn)
	repo := &pb.Repository{StorageName: "default", RelativePath: "fixture.git", GlRepository: "project-1", GlProjectPath: "fixture"}
	route := func(w http.ResponseWriter, r *http.Request) error {
		proto := r.Header.Get("Git-Protocol")
		switch {
		case r.Method == "POST" && r.URL.Path == "/api/v4/internal/allowed":
			w.Header().Set("Content-Type", "application/json")
			_, err := io.WriteString(w, `{"status":true}`)
			return err
		case r.Method == "POST" && r.URL.Path == "/api/v4/internal/pre_receive":
			w.Header().Set("Content-Type", "application/json")
			_, err := io.WriteString(w, `{"reference_counter_increased":true}`)
			return err
		case r.Method == "POST" && r.URL.Path == "/api/v4/internal/post_receive":
			w.Header().Set("Content-Type", "application/json")
			_, err := io.WriteString(w, `{"reference_counter_decreased":true}`)
			return err
		case r.Method == "POST" && r.URL.Path == "/alice/perf.git/git-receive-pack":
			w.Header().Set("Content-Type", "application/x-git-receive-pack-result")
			return receive(service, repo, w, r)
		case r.Method == "GET" && r.URL.Path == "/alice/perf.git/info/refs":
			kind := r.URL.Query().Get("service")
			info := service.InfoRefsUploadPack
			if kind == "git-receive-pack" {
				info = service.InfoRefsReceivePack
			} else if kind != "git-upload-pack" {
				http.NotFound(w, r)
				return nil
			}
			w.Header().Set("Content-Type", "application/x-"+kind+"-advertisement")
			stream, err := info(r.Context(), &pb.InfoRefsRequest{Repository: repo, GitProtocol: proto})
			if err != nil {
				return err
			}
			for {
				part, err := stream.Recv()
				if err == io.EOF {
					return nil
				}
				if err != nil {
					return err
				}
				if _, err = w.Write(part.Data); err != nil {
					return err
				}
			}
		case r.Method == "POST" && r.URL.Path == "/alice/perf.git/git-upload-pack":
			w.Header().Set("Content-Type", "application/x-git-upload-pack-result")
			var in io.Reader = r.Body
			if r.Header.Get("Content-Encoding") == "gzip" {
				reader, err := gzip.NewReader(in)
				if err != nil {
					return err
				}
				defer reader.Close()
				in = reader
			}
			ctx, waiter := registry.Register(r.Context(), func(c client.SidechannelConn) error {
				if _, err := io.Copy(c, in); err != nil {
					return err
				}
				if err := c.CloseWrite(); err != nil {
					return err
				}
				_, err := io.Copy(w, c)
				return err
			})
			_, err := service.PostUploadPackWithSidechannel(ctx, &pb.PostUploadPackWithSidechannelRequest{Repository: repo, GitProtocol: proto})
			closed := waiter.Close()
			if err != nil {
				return err
			}
			return closed
		default:
			http.NotFound(w, r)
			return nil
		}
	}
	listener, err := net.Listen("tcp", "127.0.0.1:"+os.Args[2])
	if err != nil {
		log.Fatal(err)
	}
	handler := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := route(w, r); err != nil {
			log.Print(err)
			panic(http.ErrAbortHandler)
		}
	})
	server := http.Server{Handler: handler, ReadHeaderTimeout: 10 * time.Second, ReadTimeout: 120 * time.Second, WriteTimeout: 120 * time.Second}
	log.Fatal(server.Serve(listener))
}
