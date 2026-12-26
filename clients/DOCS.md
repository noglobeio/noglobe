# The documentation of the client libraries

Each library has a detailed `README.md` and a wiki. The wiki is written in
`clients/<language>/docs/wiki/`; the workflow *Wiki* of the library's repository copies it to
GitHub after a release. The pages have the same names in all languages, so that somebody who knows
one library finds everything in another.

## Rules

- For a developer who has never seen noglobe. Say what a thing is for before how it is called.
  Short sentences, plain words, no advertising, no comparison with other products.
- **Every example works as it is written**, imports included, and has been run against
  `clients/test-server.mjs`. Do not describe what the library cannot do; what was not tested is
  said to be not tested.
- The running example is a company that sends its customers a statement as a PDF: bucket
  `statements`, key `2026/12/customer-1842.pdf`, kept for 90 days, link for 30.
- Names, addresses and keys in examples are invented: `https://files.example.com`,
  `NOGLOBE_ACCESS_KEY` and `NOGLOBE_SECRET_KEY` from the environment. Never a real secret, never
  personal data in a key or a file name without saying that it would be visible in the link.
- Links between wiki pages are relative: `[Links](Links.md)`. Links from the README to the wiki
  are absolute, because the README is also shown by the package registry:
  `https://github.com/noglobeio/noglobe-<language>/blob/main/docs/wiki/Links.md`. Links to the
  server's documentation go to `https://noglobe.io/docs/…`.
- The documentation is not part of the published package, apart from the README.

## The pages

| Page | What it answers |
|---|---|
| `Home.md` | What is this, what does it need, the shortest useful program, a list of the pages |
| `Getting-started.md` | Install it; make a bucket and a key in the console (**Buckets > Connect an application**); the first program, step by step, and what it prints; what to check when it does not work |
| `Send-a-file-to-a-customer.md` | The whole case in the framework most people use in this language: make or receive the PDF, upload it with an end, make the link, put it into the mail, handle errors, make it safe to run the job twice. What a link does and does not protect |
| `Files.md` | Every method for files with all options, what it returns, its errors, and an example: upload from memory, file and stream; metadata; content type; ends; not overwriting; download; list; delete |
| `Links.md` | Links to download and to upload, how long they live, the name of the saved file, `publicEndpoint`, uploads directly from a browser (with the CORS rule of the bucket), how to end a link early |
| `Administration.md` | The key it needs and its policy; common tasks (bucket, user, access key for an application, policy, lifecycle); a table of all calls, grouped; `request` for the rest |
| `Errors-and-retries.md` | The error type, a table of the usual codes with cause and remedy, what is repeated and what is not, time limits |
| `Configuration.md` | Every option of both classes, certificates of an own authority, proxies as far as supported, use from many threads or tasks, one object for the whole program, how to test an application that uses the library |
| `Upgrading-from-0.4.md` | Why there is no login any more, what to do step by step, a table from old names to new ones |

## The README

What it is in two sentences, badges for version and licence, install, "Send a file to a customer"
as a complete program, the key and its policy, a short example of each task for files, links and
administration, a table of all methods for files, errors, configuration in short, the versions it
needs and was tested with, a link to every wiki page, how to contribute (in noglobeio/noglobe,
folder `clients/`), licence. Detailed, but readable in five minutes.
