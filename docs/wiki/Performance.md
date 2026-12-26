# Performance

How noglobe compares with RustFS, MinIO, Garage and SeaweedFS under identical
conditions, where it is slower, and what happens when the load keeps growing.
Every number is in [one CSV file](../benchmarks/results.csv).

## How it was measured

- One laptop, one virtual machine with 8 CPUs. The server under test had 4 CPUs
  and 4 GiB of memory, the load generator had the other 4 CPUs. One system ran at
  a time, on a fresh volume on the same disk.
- Every system ran with one data directory and otherwise default settings.
- Versions: RustFS 1.1.0, MinIO RELEASE.2026-12-21, Garage 2.3.0, SeaweedFS 4.56.
- The laptop ran on battery in its power saving mode throughout. All systems were
  measured in that state, so they compare with each other, but servers and
  plugged-in computers reach more.
- In the search for limits, all systems went through one kind of request before the
  next kind began, so that changes on the machine hit everybody alike. Writing 4 and
  64 KiB with 32, 512 and 1,024 connections was measured twice, in the opposite
  order, because the disk was busier the first time. The better round counts, for
  every system. RustFS and MinIO gained up to 80 % by that.
- noglobe was version 0.3. Its four-node results were measured again after the last
  change, forty minutes after the others.

**Read these as a comparison, not as a promise.** Requests over a virtual network
inside one machine, short runs and a laptop's disk say little about your hardware.
Repeat them there with [bench/](../../bench/README.md).

**Flushing matters.** noglobe confirms a write only once it is on stable storage.
Garage and SeaweedFS do not flush by default, so a power failure can lose writes
they have already confirmed. Both were therefore measured twice; "flushing" is the
same program with that switched on.

## What stands out

- **Small and medium objects are the strong side of noglobe**, for reading and even
  more for writing, although every write is flushed.
- **Under overload it slows down instead of failing.** With 16,000 connections
  writing 64 KiB objects, RustFS ran out of memory and was ended by the system, MinIO
  had been refusing most requests since 2,048, and noglobe, Garage and SeaweedFS
  answered everything. noglobe did so with a fraction of the waiting time.
- **Large objects on four servers are about even.** With 16 MiB objects RustFS writes
  as fast as noglobe, and MinIO reads them faster. The traffic between the nodes of
  noglobe is encrypted; in this setup that of RustFS and MinIO is not.
- **Other systems are ahead in places:** Garage needs far less memory under normal
  load (tens of MiB), writes single 1 MiB objects faster if it does not flush, and on
  four nodes 64 KiB objects with 32 connections. SeaweedFS is ahead for a single
  stream of 256 MiB.
- **When a node dies**, the longest wait was 0.3 seconds, and up to 0.9 in other
  runs. The longest waits belong to the death of the leader, because the others then
  elect a new one. Garage has no leader and waited 0.2 seconds.

## Speed of one server

Grafana k6, 32 parallel requests, requests per second. The best value of each row
is bold.

<!-- table:k6 -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB | **10,021** | 1,740 | 2,896 | 1,851 | 207 | 8,031 | 2,840 |
| GET 4 KiB | **44,050** | 31,032 | 19,948 | 4,125 | 4,204 | 18,200 | 17,380 |
| PUT 64 KiB | **4,455** | 1,641 | 2,471 | 1,631 | 199 | 3,231 | 1,925 |
| GET 64 KiB | **39,028** | 31,228 | 15,689 | 2,236 | 2,264 | 12,985 | 14,309 |
| PUT 1 MiB | **938** | 507 | 508 | 489 | 165 | 317 | 256 |
| GET 1 MiB | **6,621** | 4,929 | 3,999 | 789 | 826 | 4,278 | 3,537 |
| PUT 16 MiB | **60.5** | 44.4 | 50.5 | 34.1 | 21 | 19 | 17.5 |
| GET 16 MiB | **453** | 282 | 375 | 54.5 | 54.9 | 221 | 202 |
| MIXED 64 KiB | **10,571** | 5,470 | 5,671 | 2,010 | 605 | 6,669 | 4,104 |
| HEAD 4 KiB | **54,623** | 43,494 | 26,120 | 9,923 | 9,914 | 27,401 | 29,387 |
| LIST 1000 keys | **1,275** | 423 | 117 | 86.3 | 85.5 | 337 | 320 |
| CHURN 4 KiB | **15,119** | 2,862 | 5,166 | 3,084 | 236 | 7,905 | 3,000 |

<!-- end -->

The slowest one percent of the requests took at least this many milliseconds:

<!-- table:k6-p99 -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB | 26.4 | 39 | 26.7 | 38.2 | 351 | 8.4 | 28.4 |
| GET 4 KiB | 3.1 | 4.4 | 5.6 | 14.6 | 14.4 | 4.3 | 4.8 |
| PUT 64 KiB | 21.4 | 44.3 | 29.1 | 43.1 | 328 | 20.4 | 33.3 |
| GET 64 KiB | 3.3 | 4.3 | 8.1 | 22.8 | 22.4 | 7.2 | 5.9 |
| PUT 1 MiB | 61.3 | 108 | 121 | 131 | 377 | 2,161 | 302 |
| GET 1 MiB | 10.9 | 16.9 | 27.9 | 59.9 | 53.4 | 18 | 21.1 |
| PUT 16 MiB | 503 | 241 | 274 | 2,145 | 692 | 2,446 | 1,642 |
| GET 16 MiB | 33.2 | 62 | 43.3 | 1,458 | 174 | 79.8 | 93.4 |
| MIXED 64 KiB | 19.1 | 25.7 | 26.4 | 31.5 | 121 | 12 | 31.2 |
| HEAD 4 KiB | 2.4 | 3.1 | 3.7 | 5.7 | 5.6 | 3.3 | 3 |
| LIST 1000 keys | 43.7 | 186 | 463 | 1,031 | 746 | 146 | 199 |
| CHURN 4 KiB | 7.2 | 25.9 | 24.1 | 29.4 | 445 | 12.3 | 30.6 |

<!-- end -->

ApacheBench, with 1, 32 and 128 connections, requests per second. These numbers and
the flushes below were measured the night before with **noglobe 0.2**:

<!-- table:ab -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB, 1 | **2,392** | 416 | 663 | 1,094 | 136 | 1,148 | 199 |
| PUT 4 KiB, 32 | **18,578** | 602 | 589 | 1,856 | 180 | 5,225 | 866 |
| PUT 4 KiB, 128 | **25,721** | 618 | 606 | 1,038 | 173 | 6,223 | 1,120 |
| GET 4 KiB, 1 | **11,592** | 5,633 | 4,024 | 1,352 | 1,410 | 2,308 | 2,367 |
| GET 4 KiB, 32 | **58,843** | 36,223 | 20,278 | 4,353 | 4,397 | 20,407 | 20,785 |
| GET 4 KiB, 128 | **58,085** | 37,892 | 20,280 | 4,361 | 4,299 | 21,800 | 21,993 |
| PUT 64 KiB, 1 | **1,108** | 552 | 484 | 925 | 114 | 633 | 101 |
| PUT 64 KiB, 32 | **3,254** | 715 | 494 | 1,558 | 167 | 2,838 | 1,011 |
| PUT 64 KiB, 128 | **6,719** | 666 | 469 | 944 | 154 | 4,353 | 619 |
| GET 64 KiB, 1 | **9,613** | 6,565 | 3,462 | 933 | 942 | 2,134 | 2,157 |
| GET 64 KiB, 32 | **50,580** | 35,760 | 16,675 | 2,647 | 2,513 | 10,972 | 18,630 |
| GET 64 KiB, 128 | **47,616** | 36,448 | 16,366 | 2,545 | 2,433 | 19,680 | 19,548 |
| PUT 1 MiB, 1 | 170 | 150 | 146 | **295** | 101 | 80 | 70 |
| PUT 1 MiB, 32 | **947** | 318 | 313 | 486 | 158 | 314 | 257 |
| PUT 1 MiB, 128 | **1,150** | 296 | 196 | 404 | 135 | 291 | 246 |
| GET 1 MiB, 1 | **1,935** | 1,261 | 1,139 | 372 | 368 | 949 | 934 |
| GET 1 MiB, 32 | 7,072 | 5,374 | 2,624 | 955 | 929 | **7,270** | 7,268 |
| GET 1 MiB, 128 | 6,780 | 5,129 | 5,154 | 926 | 906 | 6,479 | **6,913** |

<!-- end -->

## Processor, memory and disk

Read from the containers every two seconds during the k6 run above.

Processor time per request in milliseconds, all threads together:

| | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| PUT 4 KiB | **0.17** | 0.68 | 0.70 | 0.84 | 0.51 |
| GET 4 KiB | **0.06** | 0.11 | 0.21 | 0.55 | 0.22 |
| PUT 64 KiB | **0.36** | 1.01 | 1.07 | 1.17 | 1.26 |
| GET 64 KiB | **0.08** | 0.12 | 0.27 | 0.94 | 0.31 |
| PUT 1 MiB | **2.7** | 6.1 | 5.9 | 5.2 | 12.7 |
| GET 1 MiB | **0.52** | 0.79 | 1.00 | 2.80 | 0.93 |
| PUT 16 MiB | **45** | 71 | 71 | 74 | 199 |
| GET 16 MiB | **7.4** | 13.7 | 10.8 | 39.6 | 17.9 |

Highest memory of the process in MiB, without the file cache of the system:

| | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| Whole run | 224 | 370 | 737 | **40** | 1,471 |

Written to the disk in KiB per uploaded object. Garage and SeaweedFS do not flush
here, so part of their data was still in memory when the measurement ended:

| | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| PUT 4 KiB | 24.9 | **10.8** | 13.5 | (2.5) | (6.3) |
| PUT 64 KiB | **67.5** | 71.8 | 81.4 | (3.8) | (58.5) |

noglobe writes about twice as much as RustFS and MinIO for very small objects: they
go to the log first and to the database later. That is the price of the short
waiting times.

## Flushes

How often the disk was told to make data permanent, per uploaded object:

<!-- table:flushes -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB, 1 | 1 | 7.1 | 4.9 | 0 | 23.4 | 0.1 | 6.3 |
| PUT 4 KiB, 32 | 0.1 | 7.2 | 4.6 | 0 | 15.5 | 0 | 3.7 |
| PUT 4 KiB, 128 | 0.1 | 7.4 | 4.7 | 0.1 | 17.2 | 0 | 3.9 |
| PUT 64 KiB, 1 | 3.1 | 7.1 | 4.3 | 0.1 | 23.4 | 0.1 | 6.5 |
| PUT 64 KiB, 32 | 0.4 | 7.2 | 4.4 | 0 | 15.9 | 0 | 3.7 |
| PUT 64 KiB, 128 | 0.2 | 7.4 | 4.4 | 0.1 | 18.4 | 0 | 3.7 |
| PUT 1 MiB, 1 | 4.3 | 9.5 | 6.3 | 0.2 | 26.6 | 0.6 | 6.7 |
| PUT 1 MiB, 32 | 0.6 | 9.4 | 5.4 | 0.1 | 15.8 | 0.2 | 5.5 |
| PUT 1 MiB, 128 | 0.3 | 9.9 | 5.4 | 0.1 | 19 | 0.2 | 5.2 |

<!-- end -->

One flush serves every upload that is waiting at that moment, which is why the
number falls as the load grows. A value near 0 has two possible reasons: for
noglobe many uploads shared a flush, for Garage and SeaweedFS in their default
setting there was none.

## What packs and prepared space changed

The version before and after [this design](../adr/ADR-018-packs.md), measured one
after the other on the same day:

| | Requests/s before | after | Context switches per request before | after |
|---|---:|---:|---:|---:|
| PUT 64 KiB, 1 connection | 383 | **1,082** | 34.8 | 31.8 |
| PUT 64 KiB, 32 | 2,198 | **5,421** | 14.8 | 4.1 |
| PUT 64 KiB, 512 | 4,552 | **10,516** | 17.3 | 2.5 |
| PUT 64 KiB, 16,000 | 89, 61 % failed | **9,122**, none failed | 460 | 5.9 |
| PUT 1 MiB, 64 | 698 | **888** | 27.4 | 17.0 |
| PUT 16 MiB, 32 | 50 | 51 | 161 | 381 |
| PUT 4 KiB, 128 | 15,501 | 15,494 | 0.9 | 1.2 |
| GET 64 KiB, 512 | 33,948 | **39,011** | 2.8 | 0.5 |
| GET 4 KiB, 512 (mean of 4) | **63,100** | 58,900 | 0.5 | 0.6 |

Version 0.3 changed the memory allocator and how the log is flushed. Reading 4 KiB
objects with 512 connections went from 55,700 to 101,400 requests per second, and
uploads of 64 KiB write half as much to the disk as before.

## Four servers

Four nodes with 1 CPU and 1 GiB of memory each, requests spread over all of them,
requests per second; the number after the size is the number of connections.

<!-- table:cluster -->

|  | noglobe | RustFS | MinIO | Garage |
|---|---:|---:|---:|---:|
| PUT 4 KiB, 32 | **3,992** | 650 | 596 | 1,960 |
| PUT 4 KiB, 256 | **5,115** | 471 | 700 | 1,854 |
| GET 4 KiB, 32 | **27,388** | 3,552 | 5,752 | 11,094 |
| GET 4 KiB, 256 | **61,246** | 4,037 | 6,072 | 11,454 |
| PUT 64 KiB, 32 | 823 | 386 | 327 | **844** |
| PUT 64 KiB, 256 | **1,718** | 305 | 376 | 812 |
| GET 64 KiB, 32 | **20,218** | 3,080 | 3,577 | 5,927 |
| GET 64 KiB, 256 | **33,470** | 3,381 | 4,421 | 6,353 |
| PUT 1 MiB, 32 | **245** | 156 | 117 | 141 |
| PUT 1 MiB, 256 | **232** | 118 | 79.8 | 133 |
| GET 1 MiB, 32 | **3,829** | 734 | 1,360 | 1,028 |
| GET 1 MiB, 256 | **4,813** | 736 | 1,419 | 1,332 |
| PUT 16 MiB, 16 | 23.2 | **24** | 18 | 7.8 |
| GET 16 MiB, 16 | 152 | 42.6 | **178** | 58.1 |

<!-- end -->

Up to 1 MiB noglobe keeps three full copies, as Garage always does. Larger objects are
erasure-coded with two data and two parity parts, which RustFS and MinIO do for all
sizes.

One of the four nodes was killed while clients read and wrote 64 KiB objects:

<!-- table:killed -->

|  | Requests/s | Mean ms | p99 ms | Longest ms | Failed % |
|---|---:|---:|---:|---:|---:|
| noglobe | 2,234 | 28.5 | 222 | 344 | 0.06 |
| RustFS | 884 | 71.6 | 335 | 574 | 0.15 |
| MinIO | 868 | 72.7 | 441 | 732 | 0.15 |
| Garage | 2,166 | 29.5 | 85.4 | 196 | 0.05 |

<!-- end -->

## Reading from 100,000 objects

The other tests read a few objects again and again. Here every request asks for
another one of 100,000 objects of 4 KiB, with 64 and 512 connections:

<!-- table:many -->

|  | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| GET 4 KiB, 64 | **61,909** | 19,413 | 19,100 | 4,195 | 16,875 |
| GET 4 KiB, 512 | **65,860** | 22,137 | 19,999 | 3,744 | 16,562 |

<!-- end -->

## Limits

The load was raised step by step until a server stopped answering or most
requests failed. Each cell shows requests per second and the mean response time.
"Ended" means the test had stopped at an earlier step.

### Reading 4 KiB

<!-- table:limit-get-4kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 94,870<br>0.3 ms | 44,549<br>0.7 ms | 20,930<br>1.5 ms | 4,360<br>7.3 ms | 17,890<br>1.8 ms |
| 128 | 106,089<br>1.2 ms | 48,960<br>2.6 ms | 22,955<br>5.6 ms | 4,084<br>31.3 ms | 22,062<br>5.8 ms |
| 512 | 101,434<br>5 ms | 47,376<br>10.8 ms | 22,829<br>22.4 ms | 3,642<br>139 ms | 25,767<br>19.9 ms |
| 1,024 | 96,530<br>10.6 ms | 46,842<br>21.8 ms | 21,898<br>46.8 ms | 3,655<br>274 ms | 24,995<br>41 ms |
| 2,048 | 94,596<br>21.7 ms | 37,522<br>54.3 ms | 21,390<br>95.7 ms | 3,543<br>552 ms | 22,825<br>89 ms |
| 4,096 | 87,194<br>47 ms | 38,328<br>107 ms | 21,227<br>193 ms | 3,736<br>1,082 ms | 21,142<br>191 ms |
| 8,192 | 87,924<br>93.3 ms | 37,969<br>217 ms | 18,544<br>443 ms | 3,586<br>2,186 ms | 20,030<br>404 ms |
| 16,000 | 85,686<br>187 ms | 35,529<br>418 ms | 15,037<br>1,073 ms<br>0.2 % failed | 3,857<br>4,332 ms | 17,638<br>906 ms |

<!-- end -->

### Writing 4 KiB

<!-- table:limit-put-4kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 11,686<br>2.7 ms | 2,283<br>14 ms | 3,472<br>9.2 ms | 1,845<br>17.4 ms | 8,223<br>3.9 ms |
| 128 | 15,821<br>8.1 ms | 1,489<br>85.3 ms | 3,067<br>41.7 ms | 1,560<br>81.9 ms | 8,295<br>15.5 ms |
| 512 | 19,261<br>26.6 ms | 2,218<br>226 ms | 3,260<br>153 ms | 1,419<br>350 ms | 8,878<br>57.4 ms |
| 1,024 | 19,427<br>52.2 ms | 1,900<br>503 ms | 2,707<br>358 ms | 1,345<br>756 ms | 9,002<br>114 ms |
| 2,048 | 15,229<br>134 ms | 1,674<br>1,111 ms | 1,790<br>669 ms<br>61.2 % failed | 1,349<br>1,505 ms | 7,885<br>254 ms |
| 4,096 | 14,989<br>270 ms | 1,671<br>1,699 ms | ended | 1,199<br>3,242 ms | 6,475<br>626 ms |
| 8,192 | 12,549<br>654 ms | 1,583<br>3,062 ms | ended | 1,124<br>6,851 ms | 6,449<br>1,190 ms |
| 16,000 | 14,758<br>1,036 ms | 1,411<br>5,719 ms | ended | 665<br>8,030 ms | 4,521<br>3,313 ms |

<!-- end -->

### Reading 64 KiB

<!-- table:limit-get-64kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 64,761<br>0.5 ms | 40,079<br>0.8 ms | 15,535<br>2.1 ms | 2,249<br>14.2 ms | 13,009<br>2.5 ms |
| 128 | 66,768<br>1.9 ms | 42,982<br>3 ms | 16,020<br>8 ms | 2,153<br>59.4 ms | 16,334<br>7.8 ms |
| 512 | 59,517<br>8.6 ms | 38,500<br>13.3 ms | 15,451<br>33.2 ms | 2,096<br>238 ms | 19,801<br>25.8 ms |
| 1,024 | 59,577<br>17.2 ms | 41,018<br>24.9 ms | 16,147<br>63.4 ms | 1,964<br>496 ms | 19,117<br>53.5 ms |
| 2,048 | 67,786<br>30.2 ms | 35,869<br>56.7 ms | 14,720<br>139 ms | 1,864<br>1,002 ms | 16,938<br>121 ms |
| 4,096 | 56,899<br>71.9 ms | 34,751<br>119 ms | 12,918<br>302 ms<br>3.8 % failed | 2,000<br>1,950 ms | 15,432<br>264 ms |
| 8,192 | 59,110<br>138 ms | 31,577<br>263 ms | 13,807<br>576 ms<br>2.4 % failed | 1,931<br>3,987 ms | 14,528<br>566 ms |
| 16,000 | 41,430<br>386 ms | 29,603<br>538 ms | 10,609<br>1,403 ms<br>15.4 % failed | 2,009<br>6,184 ms | 11,798<br>1,371 ms |

<!-- end -->

### Writing 64 KiB

<!-- table:limit-put-64kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 5,253<br>6.1 ms | 1,881<br>17 ms | 2,210<br>14.5 ms | 1,580<br>20.3 ms | 3,211<br>10 ms |
| 128 | 7,288<br>17.5 ms | 815<br>156 ms | 1,959<br>65 ms | 1,346<br>94.4 ms | 3,218<br>39.9 ms |
| 512 | 9,260<br>55.1 ms | 1,581<br>316 ms | 2,368<br>211 ms | 1,187<br>412 ms | 3,235<br>157 ms |
| 1,024 | 9,763<br>104 ms | 1,483<br>680 ms | 2,338<br>438 ms | 1,247<br>834 ms | 3,074<br>328 ms |
| 2,048 | 9,802<br>207 ms | 1,391<br>1,510 ms | 1,657<br>795 ms<br>77 % failed | 1,116<br>1,802 ms | 3,058<br>662 ms |
| 4,096 | 9,568<br>422 ms | 935<br>3,436 ms | ended | 1,074<br>3,903 ms | 2,831<br>1,414 ms |
| 8,192 | 9,019<br>885 ms | 974<br>3,446 ms | ended | 946<br>7,063 ms | 2,296<br>3,198 ms |
| 16,000 | 7,352<br>2,072 ms | **crashed** | ended | 284<br>8,977 ms | 1,059<br>6,188 ms |

<!-- end -->

### Reading 16 MiB

<!-- table:limit-get-16mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 8 | 530<br>15.1 ms | 283<br>28.3 ms | 394<br>20.3 ms | 49.2<br>161 ms | – |
| 32 | 461<br>69.4 ms | 235<br>134 ms | 333<br>95.1 ms | 51.1<br>592 ms | – |
| 128 | 392<br>318 ms | 214<br>565 ms | 262<br>469 ms | 51.1<br>2,364 ms | – |
| 256 | 372<br>652 ms | 209<br>1,090 ms | 214<br>1,057 ms | 51.1<br>4,700 ms | – |
| 512 | 352<br>1,303 ms | 217<br>1,817 ms | 198<br>2,156 ms | none finished | – |
| 1,024 | 374<br>2,734 ms | 222<br>4,724 ms | 176<br>3,831 ms | none finished | – |

<!-- end -->

### Writing 16 MiB

<!-- table:limit-put-16mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 8 | 58.5<br>135 ms | 44.1<br>178 ms | 44.7<br>176 ms | 33<br>234 ms | none finished |
| 32 | 71.5<br>425 ms | 47.3<br>648 ms | 45.7<br>660 ms | 29<br>1,009 ms | **crashed** |
| 128 | 51.1<br>1,846 ms | 27.2<br>2,637 ms | 41.5<br>2,305 ms | 16.6<br>3,522 ms | ended |
| 256 | 51.1<br>3,733 ms | 24.4<br>3,365 ms | 30.6<br>3,911 ms | none finished | ended |
| 512 | 51.1<br>3,797 ms | **crashed** | 12.6<br>3,682 ms | **crashed** | ended |
| 1,024 | 51.3<br>8,170 ms | ended | 23.4<br>3,755 ms<br>54.5 % failed | ended | ended |

<!-- end -->

### Reading 256 MiB

<!-- table:limit-get-256mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 1 | 6.2<br>161 ms | 8.2<br>120 ms | 6.6<br>150 ms | 1.6<br>614 ms | 10.8<br>92.8 ms |
| 4 | 29.6<br>135 ms | 16.8<br>235 ms | 27.8<br>142 ms | 3.2<br>1,247 ms | 14.2<br>278 ms |
| 16 | 32<br>469 ms | 11.2<br>1,257 ms | 27.4<br>556 ms | 2.6<br>4,908 ms | 9.8<br>1,342 ms |
| 64 | 25.6<br>2,112 ms | 1.4<br>4,820 ms | 12.8<br>2,927 ms | none finished | 10.4<br>4,200 ms |
| 256 | none finished | 2<br>4,845 ms | none finished | none finished | none finished |

<!-- end -->

### Writing 256 MiB

<!-- table:limit-put-256mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 1 | 1.2<br>692 ms | 1<br>918 ms | 1.2<br>760 ms | 1.2<br>707 ms | none finished |
| 4 | 2<br>1,395 ms | 2<br>1,325 ms | 2<br>1,422 ms | 1<br>1,974 ms | 1<br>3,220 ms |
| 16 | 4<br>3,986 ms | none finished | 0.5<br>3,932 ms | none finished | none finished |
| 64 | none finished | none finished | none finished | none finished | **crashed** |

<!-- end -->

"None finished" means that no request was complete when the step ended after a few
seconds, not that requests failed. SeaweedFS creates its volume files during the
first writes, which is why some of its first writing steps are empty. With 16 MiB objects it
was ended by the system while the objects to read were being uploaded, so its column
is empty there; the k6 table has a value. Steps with 256 MiB objects are short because
the disk would fill up, so differences there are rough.
