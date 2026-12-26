// The first program for each library: store a file, keep it for 90 days and
// make a link that works for 30. Shown after an application got its key.

export const SNIPPETS: { id: string; label: string; install: string; code: string }[] = [
  {
    id: "java",
    label: "Java",
    install: 'implementation("io.noglobe:noglobe-client:0.5.0")',
    code: `import io.noglobe.client.NoglobeClient;
import io.noglobe.client.UploadOptions;
import java.nio.file.Path;
import java.time.Duration;

NoglobeClient storage = NoglobeClient.builder()
    .endpoint("{endpoint}")
    .accessKey(System.getenv("NOGLOBE_ACCESS_KEY"))
    .secretKey(System.getenv("NOGLOBE_SECRET_KEY"))
    .build();

storage.uploadFile("{bucket}", "2026/customer-1842.pdf", Path.of("statement.pdf"),
    new UploadOptions().expiresIn(Duration.ofDays(90)));
String link = storage.createLink("{bucket}", "2026/customer-1842.pdf", Duration.ofDays(30));
System.out.println(link);`,
  },
  {
    id: "js",
    label: "JavaScript",
    install: "npm install @noglobe/client",
    code: `import { NoglobeClient } from "@noglobe/client";

const DAY = 86_400; // seconds

const storage = new NoglobeClient({
  endpoint: "{endpoint}",
  accessKey: process.env.NOGLOBE_ACCESS_KEY,
  secretKey: process.env.NOGLOBE_SECRET_KEY,
});

await storage.uploadFile("{bucket}", "2026/customer-1842.pdf", "statement.pdf", { expiresIn: 90 * DAY });
const link = await storage.createLink("{bucket}", "2026/customer-1842.pdf", 30 * DAY);
console.log(link);`,
  },
  {
    id: "python",
    label: "Python",
    install: "pip install noglobe",
    code: `import os
from datetime import timedelta

from noglobe import NoglobeClient

storage = NoglobeClient(
    endpoint="{endpoint}",
    access_key=os.environ["NOGLOBE_ACCESS_KEY"],
    secret_key=os.environ["NOGLOBE_SECRET_KEY"],
)

storage.upload_file("{bucket}", "2026/customer-1842.pdf", "statement.pdf", expires_in=timedelta(days=90))
link = storage.create_link("{bucket}", "2026/customer-1842.pdf", timedelta(days=30))
print(link)`,
  },
  {
    id: "csharp",
    label: "C#",
    install: "dotnet add package Noglobe.Client",
    code: `using Noglobe;

var storage = new NoglobeClient(new NoglobeOptions
{
    Endpoint = "{endpoint}",
    AccessKey = Environment.GetEnvironmentVariable("NOGLOBE_ACCESS_KEY")!,
    SecretKey = Environment.GetEnvironmentVariable("NOGLOBE_SECRET_KEY")!,
});

await storage.UploadFileAsync("{bucket}", "2026/customer-1842.pdf", "statement.pdf",
    new() { ExpiresIn = TimeSpan.FromDays(90) });
var link = storage.CreateLink("{bucket}", "2026/customer-1842.pdf", TimeSpan.FromDays(30));
Console.WriteLine(link);`,
  },
  {
    id: "go",
    label: "Go",
    install: "go get github.com/noglobeio/noglobe-go",
    code: `package main

import (
	"context"
	"fmt"
	"log"
	"os"
	"time"

	"github.com/noglobeio/noglobe-go"
)

const day = 24 * time.Hour

func main() {
	storage, err := noglobe.NewClient(noglobe.Config{
		Endpoint:  "{endpoint}",
		AccessKey: os.Getenv("NOGLOBE_ACCESS_KEY"),
		SecretKey: os.Getenv("NOGLOBE_SECRET_KEY"),
	})
	if err != nil {
		log.Fatal(err)
	}
	_, err = storage.UploadFile(context.Background(), "{bucket}", "2026/customer-1842.pdf", "statement.pdf",
		&noglobe.UploadOptions{ExpiresIn: 90 * day})
	if err != nil {
		log.Fatal(err)
	}
	link, err := storage.CreateLink("{bucket}", "2026/customer-1842.pdf", 30*day, nil)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(link)
}`,
  },
  {
    id: "php",
    label: "PHP",
    install: "composer require noglobe/client",
    code: `<?php
require 'vendor/autoload.php';

const DAY = 86_400; // seconds

$storage = new Noglobe\\Client(
    endpoint: '{endpoint}',
    accessKey: getenv('NOGLOBE_ACCESS_KEY'),
    secretKey: getenv('NOGLOBE_SECRET_KEY'),
);

$storage->uploadFile('{bucket}', '2026/customer-1842.pdf', 'statement.pdf', expiresIn: 90 * DAY);
echo $storage->createLink('{bucket}', '2026/customer-1842.pdf', 30 * DAY), "\\n";`,
  },
  {
    id: "ruby",
    label: "Ruby",
    install: "gem install noglobe",
    code: `require "noglobe"

DAY = 86_400 # seconds

storage = Noglobe::Client.new(
  endpoint: "{endpoint}",
  access_key: ENV.fetch("NOGLOBE_ACCESS_KEY"),
  secret_key: ENV.fetch("NOGLOBE_SECRET_KEY")
)

storage.upload_file("{bucket}", "2026/customer-1842.pdf", "statement.pdf", expires_in: 90 * DAY)
puts storage.create_link("{bucket}", "2026/customer-1842.pdf", expires_in: 30 * DAY)`,
  },
  {
    id: "rust",
    label: "Rust",
    install: "cargo add noglobe-client && cargo add tokio --features macros,rt-multi-thread",
    code: `use std::{env, time::Duration};

use noglobe::{Client, LinkOptions, UploadOptions};

const DAY: Duration = Duration::from_secs(86_400);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = Client::new("{endpoint}", env::var("NOGLOBE_ACCESS_KEY")?, env::var("NOGLOBE_SECRET_KEY")?)?;

    let options = UploadOptions::default().expires_in(90 * DAY);
    storage.upload_file("{bucket}", "2026/customer-1842.pdf", "statement.pdf", options).await?;
    let link = storage.create_link("{bucket}", "2026/customer-1842.pdf", 30 * DAY, LinkOptions::default())?;
    println!("{link}");
    Ok(())
}`,
  },
  {
    id: "swift",
    label: "Swift",
    install: '.package(url: "https://github.com/noglobeio/noglobe-swift", from: "0.5.0")',
    code: `import Foundation
import Noglobe

let env = ProcessInfo.processInfo.environment
let storage = try NoglobeClient(
    endpoint: "{endpoint}",
    accessKey: env["NOGLOBE_ACCESS_KEY"] ?? "",
    secretKey: env["NOGLOBE_SECRET_KEY"] ?? "")

try await storage.uploadFile(
    bucket: "{bucket}", key: "2026/customer-1842.pdf",
    file: URL(fileURLWithPath: "statement.pdf"), expiresIn: .days(90))
let link = try storage.createLink(
    bucket: "{bucket}", key: "2026/customer-1842.pdf", expiresIn: .days(30))
print(link)`,
  },
];
