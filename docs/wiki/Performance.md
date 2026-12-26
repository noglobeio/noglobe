# Performance

How fast noglobe is on one server and on four, what a request costs, and what happens
when the load keeps growing. Every number is in [one CSV file](../benchmarks/results.csv),
and the scripts are in [bench/](../../bench/README.md), so you can repeat all of it.

## How it was measured

- noglobe 0.4.0 in one virtual machine with 8 CPUs on a laptop (Apple silicon, on battery with
  low power mode off).
  The server had 4 CPUs and 4 GiB of memory, the load generator had the other 4 CPUs.
- One data directory on a fresh volume, otherwise default settings.
- **Every write is on stable storage before it is confirmed.** noglobe has no switch to turn
  that off, so these are the numbers with full durability.

**Read them as an example, not as a promise.** Requests over a virtual network inside one
machine, short runs and a laptop's disk say little about your hardware, your network and
your objects. Measure there before you decide.

## What stands out

- **Reading small objects:** 177,000 requests per second at most, 0.7 ms on average, with
  128 connections and four processors.
- **Writing small objects:** 17,000 uploads per second with 32 connections and 54,000 with
  8,192. More clients at a time make each flush to the disk more useful.
- **Large objects:** about 12 GiB/s reading and 2 GiB/s writing.
- **Memory:** the process stayed below 200 MiB in the test of what a request costs.
- **Four servers:** 112,000 reads and 15,000 confirmed writes of 4 KiB per second. While one
  of them was killed, 0.04 % of the requests failed, and the longest took a third of a second.
- **Overload:** with 16,000 connections it kept answering, only later. The exception is 1,024
  uploads of 16 MiB at a time: 38 % of them were refused or broken off, and the server went on.

## One server

Grafana k6 with 32 parallel requests, and 8 for objects of 16 MiB. "Mixed" is 70 % reading and 30 % writing, "churn" uploads
an object and deletes it again, which counts as two.

<!-- table:k6 -->

|  | Requests/s | MiB/s | Mean ms | p99 ms |
|---|---:|---:|---:|---:|
| PUT 4 KiB | **16,862** | 65.9 | 2.4 | 6.7 |
| GET 4 KiB | **74,575** | 291 | 0.51 | 1.9 |
| PUT 64 KiB | **6,306** | 394 | 6.7 | 16 |
| GET 64 KiB | **65,306** | 4,082 | 0.59 | 1.8 |
| PUT 1 MiB | **1,168** | 1,168 | 34.8 | 83.7 |
| GET 1 MiB | **9,588** | 9,588 | 4.3 | 7.4 |
| PUT 16 MiB | **80.1** | 1,282 | 96.6 | 225 |
| GET 16 MiB | **768** | 12,282 | 9.7 | 16.6 |
| MIXED 64 KiB | **15,815** | 988 | 2.5 | 12.3 |
| HEAD 4 KiB | **87,846** | – | 0.44 | 1.4 |
| LIST 1000 keys | **2,374** | – | 17 | 23.9 |
| CHURN 4 KiB | **29,845** | – | 1.3 | 4.5 |

<!-- end -->

ApacheBench with 1, 32 and 128 connections, always the same object. One flush to the disk
serves every upload that waits at that moment, so the number of flushes per request falls as
the load grows:

<!-- table:ab -->

|  | Requests/s | MiB/s | Mean ms | p99 ms | Flushes per request |
|---|---:|---:|---:|---:|---:|
| PUT 4 KiB, 1 | **4,110** | 16.1 | 0.24 | <1 | 1 |
| PUT 4 KiB, 32 | **8,492** | 33.2 | 3.8 | 7 | 0.13 |
| PUT 4 KiB, 128 | **29,195** | 114 | 4.4 | 12 | 0.04 |
| GET 4 KiB, 1 | **15,552** | 60.8 | 0.06 | <1 | 0 |
| GET 4 KiB, 32 | **139,851** | 546 | 0.23 | <1 | 0 |
| GET 4 KiB, 128 | **157,798** | 616 | 0.81 | 2 | 0 |
| PUT 64 KiB, 1 | **1,917** | 120 | 0.52 | 3 | 3 |
| PUT 64 KiB, 32 | **6,514** | 407 | 4.9 | 11 | 0.39 |
| PUT 64 KiB, 128 | **9,740** | 609 | 13.1 | 33 | 0.11 |
| GET 64 KiB, 1 | **14,102** | 881 | 0.07 | <1 | 0 |
| GET 64 KiB, 32 | **100,146** | 6,259 | 0.32 | <1 | 0 |
| GET 64 KiB, 128 | **101,844** | 6,365 | 1.3 | 2 | 0 |
| PUT 1 MiB, 1 | **316** | 316 | 3.2 | 7 | 4.2 |
| PUT 1 MiB, 32 | **1,195** | 1,195 | 26.8 | 59 | 0.52 |
| PUT 1 MiB, 128 | **1,699** | 1,699 | 75.3 | 2,309 | 0.22 |
| GET 1 MiB, 1 | **3,333** | 3,333 | 0.3 | <1 | 0.01 |
| GET 1 MiB, 32 | **10,818** | 10,818 | 3 | 5 | 0 |
| GET 1 MiB, 128 | **10,914** | 10,914 | 11.7 | 23 | 0 |

<!-- end -->

## What a request costs

Processor time of all threads together, highest memory of the process without the file cache
of the system, and what reaches the disk for each uploaded object, under the same load:

<!-- table:usage -->

|  | Requests/s | Processors in use | Processor ms per request | Memory, MiB | Written per object, KiB |
|---|---:|---:|---:|---:|---:|
| PUT 4 KiB | 17,911 | 1.5 | 0.08 | 103 | 6.6 |
| GET 4 KiB | 76,233 | 3.5 | 0.05 | 75.4 | – |
| PUT 64 KiB | 6,357 | 1.5 | 0.24 | 115 | 73.4 |
| GET 64 KiB | 63,879 | 3.7 | 0.06 | 90.5 | – |
| PUT 1 MiB | 1,235 | 2.2 | 1.7 | 192 | 1,051 |
| GET 1 MiB | 8,520 | 3.9 | 0.45 | 124 | – |
| PUT 16 MiB | 80.7 | 2.4 | 30.1 | 140 | 16,949 |
| GET 16 MiB | 637 | 3.8 | 6 | 101 | – |

<!-- end -->

## Reading from 100,000 objects

The other tests read a few objects again and again. Here every request asks for another one
of 100,000 objects of 4 KiB:

<!-- table:many -->

|  | Requests/s | MiB/s | Mean ms | p99 ms |
|---|---:|---:|---:|---:|
| GET 4 KiB, 64 | **142,661** | 557 | 0.45 | 0.92 |
| GET 4 KiB, 512 | **140,345** | 548 | 3.6 | 7.1 |

<!-- end -->

## Four servers

Four nodes with 1 CPU and 1 GiB of memory each, requests spread over all of them. The
traffic between the nodes is encrypted with mutual TLS. Up to 1 MiB noglobe keeps three full
copies; larger objects are erasure-coded with two data and two parity parts. The number after
the size is the number of connections.

<!-- table:cluster -->

|  | Requests/s | MiB/s | Mean ms | p99 ms |
|---|---:|---:|---:|---:|
| PUT 4 KiB, 32 | **5,729** | 22.4 | 5.6 | 20.7 |
| PUT 4 KiB, 256 | **15,046** | 58.8 | 17 | 35.6 |
| GET 4 KiB, 32 | **52,195** | 204 | 0.61 | 0.99 |
| GET 4 KiB, 256 | **111,605** | 436 | 2.3 | 3.7 |
| PUT 64 KiB, 32 | **1,646** | 103 | 19.4 | 83.1 |
| PUT 64 KiB, 256 | **3,080** | 193 | 83 | 203 |
| GET 64 KiB, 32 | **33,454** | 2,091 | 0.96 | 4 |
| GET 64 KiB, 256 | **54,797** | 3,425 | 4.7 | 9.4 |
| PUT 1 MiB, 32 | **301** | 301 | 105 | 341 |
| PUT 1 MiB, 256 | **263** | 263 | 853 | 1,376 |
| GET 1 MiB, 32 | **6,317** | 6,317 | 5.1 | 11.2 |
| GET 1 MiB, 256 | **7,439** | 7,439 | 34.4 | 57.6 |
| PUT 16 MiB, 16 | **32.1** | 514 | 477 | 571 |
| GET 16 MiB, 16 | **270** | 4,313 | 59.3 | 155 |

<!-- end -->

One of the four nodes was killed while clients read and wrote:

<!-- table:killed -->

|  | Requests/s | Mean ms | p99 ms | Longest ms | Failed % |
|---|---:|---:|---:|---:|---:|
| MIXED 64 KiB | 3,578 | 17.9 | 172 | 325 | 0.04 |

<!-- end -->

The longest waits belong to the death of the leader, because the others then elect a new one.

## Limits

More and more connections on one server, up to 16,000, until most requests fail or the
server stops answering. "None finished" means that no request was complete when a step ended
after a few seconds, not that requests failed.

### Reading 4 KiB

<!-- table:limit-get-4kib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 32 | 154,257 | 603 | 0.21 | 0.48 | 0 |
| 128 | 176,713 | 690 | 0.72 | 1.4 | 0 |
| 512 | 134,465 | 525 | 3.8 | 9.9 | 0 |
| 1,024 | 131,419 | 513 | 7.8 | 17.7 | 0 |
| 2,048 | 139,232 | 544 | 14.3 | 26.1 | 0.01 |
| 4,096 | 127,403 | 498 | 32.2 | 71.3 | 0 |
| 8,192 | 117,336 | 458 | 70 | 198 | 0 |
| 16,000 | 125,251 | 489 | 129 | 313 | 0 |

<!-- end -->

### Writing 4 KiB

<!-- table:limit-put-4kib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 32 | 18,622 | 72.7 | 1.7 | 5.3 | 0 |
| 128 | 33,783 | 132 | 3.8 | 11.1 | 0 |
| 512 | 44,754 | 175 | 11.5 | 22.5 | 0 |
| 1,024 | 45,720 | 179 | 22.4 | 41.5 | 0 |
| 2,048 | 51,495 | 201 | 39.8 | 70.2 | 0 |
| 4,096 | 45,076 | 176 | 90.8 | 203 | 0 |
| 8,192 | 54,494 | 213 | 152 | 238 | 0.01 |
| 16,000 | 50,723 | 198 | 315 | 416 | 0 |

<!-- end -->

### Reading 64 KiB

<!-- table:limit-get-64kib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 32 | 109,098 | 6,819 | 0.29 | 0.74 | 0 |
| 128 | 109,064 | 6,817 | 1.2 | 2.7 | 0 |
| 512 | 96,193 | 6,012 | 5.3 | 10.9 | 0 |
| 1,024 | 98,928 | 6,183 | 10.3 | 17.8 | 0 |
| 2,048 | 90,548 | 5,659 | 22.6 | 58.9 | 0 |
| 4,096 | 74,286 | 4,643 | 55 | 115 | 0 |
| 8,192 | 79,126 | 4,945 | 103 | 189 | 0 |
| 16,000 | 54,526 | 3,408 | 294 | 679 | 0 |

<!-- end -->

### Writing 64 KiB

<!-- table:limit-put-64kib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 32 | 6,287 | 393 | 5.1 | 14.2 | 0 |
| 128 | 10,026 | 627 | 12.8 | 35.5 | 0 |
| 512 | 12,076 | 755 | 42.1 | 85.9 | 0 |
| 1,024 | 11,972 | 748 | 85.5 | 144 | 0 |
| 2,048 | 11,046 | 690 | 179 | 279 | 0 |
| 4,096 | 5,102 | 319 | 800 | 1,230 | 0 |
| 8,192 | 8,731 | 546 | 962 | 1,251 | 0 |
| 16,000 | 8,690 | 543 | 1,693 | 2,242 | 0 |

<!-- end -->

### Reading 16 MiB

<!-- table:limit-get-16mib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 8 | 595 | 9,526 | 13.5 | 36.5 | 0 |
| 32 | 644 | 10,310 | 49.6 | 74.3 | 0 |
| 128 | 531 | 8,502 | 232 | 410 | 0 |
| 256 | 612 | 9,791 | 415 | 620 | 0 |
| 512 | 583 | 9,335 | 820 | 1,199 | 0 |
| 1,024 | 631 | 10,093 | 1,564 | 1,896 | 0 |

<!-- end -->

### Writing 16 MiB

<!-- table:limit-put-16mib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 8 | 75.9 | 1,214 | 105 | 255 | 0 |
| 32 | 126 | 2,019 | 246 | 336 | 0 |
| 128 | 102 | 1,636 | 1,143 | 1,316 | 0 |
| 256 | 102 | 1,636 | 2,043 | 2,367 | 0 |
| 512 | 100 | 1,601 | 3,266 | 4,628 | 0 |
| 1,024 | 102 | 1,630 | 4,462 | 5,771 | 37.8 |

<!-- end -->

### Reading 256 MiB

<!-- table:limit-get-256mib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 1 | 34.8 | 8,900 | 28.8 | 106 | 0 |
| 4 | 45 | 11,508 | 88.6 | 151 | 0 |
| 16 | 45.6 | 11,662 | 341 | 429 | 0 |
| 64 | 38.4 | 9,821 | 1,475 | 1,615 | 0 |
| 256 | none finished |  |  |  | 0 |

<!-- end -->

### Writing 256 MiB

Steps are short here because the disk would fill up, so take these as rough.

<!-- table:limit-put-256mib -->

| Connections | Requests/s | MiB/s | Mean ms | p99 ms | Failed % |
|---|---:|---:|---:|---:|---:|
| 1 | 2.5 | 639 | 394 | 432 | 0 |
| 4 | 4 | 1,023 | 900 | 1,163 | 0 |
| 16 | 4 | 1,022 | 2,540 | 2,548 | 0 |
| 64 | none finished |  |  |  | 0 |

<!-- end -->
