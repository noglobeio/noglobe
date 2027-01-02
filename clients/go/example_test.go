package noglobe_test

import (
	"context"
	"fmt"
	"log"
	"net/url"
	"os"
	"strings"
	"time"

	"github.com/noglobeio/noglobe-go"
)

func ExampleNewClient() {
	client, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "https://files.example.com",
		AccessKey: os.Getenv("NOGLOBE_ACCESS_KEY"),
		SecretKey: os.Getenv("NOGLOBE_SECRET_KEY"),
	})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Printf("%T\n", client)
}

func ExampleClient_Upload() {
	client, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "https://files.example.com",
		AccessKey: os.Getenv("NOGLOBE_ACCESS_KEY"),
		SecretKey: os.Getenv("NOGLOBE_SECRET_KEY"),
	})
	if err != nil {
		log.Fatal(err)
	}

	body := strings.NewReader("Hello, world!\n")
	result, err := client.Upload(context.Background(), "documents", "notes/hello.txt", body, body.Size(),
		&noglobe.UploadOptions{NoOverwrite: true})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(result.ETag)
}

func ExampleClient_CreateLink() {
	client, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "https://files.example.com",
		AccessKey: "example",
		SecretKey: "example",
	})
	if err != nil {
		log.Fatal(err)
	}

	link, err := client.CreateLink("documents", "notes/hello.txt", 15*time.Minute, nil)
	if err != nil {
		log.Fatal(err)
	}
	// The timestamp and signature change, so print only the path and lifetime.
	u, err := url.Parse(link)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(u.Path)
	fmt.Println(u.Query().Get("X-Amz-Expires"), "seconds")
	// Output:
	// /documents/notes/hello.txt
	// 900 seconds
}

func ExampleClient_List() {
	client, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "https://files.example.com",
		AccessKey: os.Getenv("NOGLOBE_ACCESS_KEY"),
		SecretKey: os.Getenv("NOGLOBE_SECRET_KEY"),
	})
	if err != nil {
		log.Fatal(err)
	}

	for object, err := range client.List(context.Background(), "documents", "notes/") {
		if err != nil {
			log.Fatal(err)
		}
		fmt.Println(object.Key, object.Size)
	}
}

func ExampleClient_CreateUploadForm() {
	client, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "https://files.example.com",
		AccessKey: "example",
		SecretKey: "example",
	})
	if err != nil {
		log.Fatal(err)
	}

	form, err := client.CreateUploadForm("documents", &noglobe.UploadFormOptions{
		KeyPrefix: "incoming/",
		MaxBytes:  1 << 20,
	})
	if err != nil {
		log.Fatal(err)
	}
	// Use the URL as the form action and include all fields as hidden inputs.
	fmt.Println(form.URL)
	fmt.Println(form.Fields["key"])
	// Output:
	// https://files.example.com/documents
	// incoming/${filename}
}
