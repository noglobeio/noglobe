# Performance

How fast noglobe is on one server and on four, what a request costs, and what happens
when the load keeps growing. Every number is in [one CSV file](../benchmarks/results.csv),
and the scripts are in [bench/](../../bench/README.md), so you can repeat all of it.

## How it was measured

- noglobe 0.4.0 in one virtual machine with 8 CPUs on a laptop (Apple silicon, plugged in).
  The server had 4 CPUs and 4 GiB of memory, the load generator had the other 4 CPUs.
- One data directory on a fresh volume, otherwise default settings.
- **Every write is on stable storage before it is confirmed.** noglobe has no switch to turn
  that off, so these are the numbers with full durability.

**Read them as an example, not as a promise.** Requests over a virtual network inside one
machine, short runs and a laptop's disk say little about your hardware, your network and
your objects. Measure there before you decide.

## What stands out

SUMMARY

## One server

Grafana k6 with 32 parallel requests, and 8 for objects of 16 MiB. "Mixed" is 70 % reading and 30 % writing, "churn" uploads
an object and deletes it again, which counts as two.

<!-- table:k6 -->
<!-- end -->

ApacheBench with 1, 32 and 128 connections, always the same object. One flush to the disk
serves every upload that waits at that moment, so the number of flushes per request falls as
the load grows:

<!-- table:ab -->
<!-- end -->

## What a request costs

Processor time of all threads together, highest memory of the process without the file cache
of the system, and what reaches the disk for each uploaded object, under the same load:

<!-- table:usage -->
<!-- end -->

## Reading from 100,000 objects

The other tests read a few objects again and again. Here every request asks for another one
of 100,000 objects of 4 KiB:

<!-- table:many -->
<!-- end -->

## Four servers

Four nodes with 1 CPU and 1 GiB of memory each, requests spread over all of them. The
traffic between the nodes is encrypted with mutual TLS. Up to 1 MiB noglobe keeps three full
copies; larger objects are erasure-coded with two data and two parity parts. The number after
the size is the number of connections.

<!-- table:cluster -->
<!-- end -->

One of the four nodes was killed while clients read and wrote:

<!-- table:killed -->
<!-- end -->

The longest waits belong to the death of the leader, because the others then elect a new one.

## Limits

More and more connections on one server, up to 16,000, until most requests fail or the
server stops answering. "None finished" means that no request was complete when a step ended
after a few seconds, not that requests failed.

### Reading 4 KiB

<!-- table:limit-get-4kib -->
<!-- end -->

### Writing 4 KiB

<!-- table:limit-put-4kib -->
<!-- end -->

### Reading 64 KiB

<!-- table:limit-get-64kib -->
<!-- end -->

### Writing 64 KiB

<!-- table:limit-put-64kib -->
<!-- end -->

### Reading 16 MiB

<!-- table:limit-get-16mib -->
<!-- end -->

### Writing 16 MiB

<!-- table:limit-put-16mib -->
<!-- end -->

### Reading 256 MiB

<!-- table:limit-get-256mib -->
<!-- end -->

### Writing 256 MiB

Steps are short here because the disk would fill up, so take these as rough.

<!-- table:limit-put-256mib -->
<!-- end -->
