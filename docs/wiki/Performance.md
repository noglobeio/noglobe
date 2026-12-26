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
  writing 64 KiB objects, RustFS and SeaweedFS ran out of memory and were ended by
  the system, MinIO had been refusing most requests since 2,048, and noglobe
  and Garage answered everything.
- **Large objects on four servers are slower than with erasure coding.** RustFS and
  MinIO write 16 MiB objects faster, and MinIO reads them faster.
- **Other systems are ahead in places:** Garage needs far less memory under normal
  load (tens of MiB) and writes single 1 MiB objects faster if it does not flush. SeaweedFS is
  ahead for a single stream of 256 MiB and for 16 MiB reads with 1,024 connections.
- **When a node dies**, the longest wait in noglobe was about two seconds, because
  the others first elect a new leader. Garage has no leader and waited 0.2 seconds.

## Speed of one server

Grafana k6, 32 parallel requests, requests per second. The best value of each row
is bold.

<!-- table:k6 -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB | **10,975** | 2,074 | 2,564 | 2,063 | 217 | 8,674 | 2,811 |
| GET 4 KiB | **43,229** | 37,561 | 22,581 | 4,275 | 4,374 | 19,601 | 19,347 |
| PUT 64 KiB | **5,391** | 2,025 | 2,596 | 1,671 | 206 | 3,465 | 1,665 |
| GET 64 KiB | **36,659** | 34,697 | 17,244 | 2,437 | 2,399 | 15,455 | 15,622 |
| PUT 1 MiB | **954** | 588 | 543 | 497 | 179 | 329 | 274 |
| GET 1 MiB | **7,797** | 4,979 | 4,443 | 910 | 864 | 4,493 | 3,912 |
| PUT 16 MiB | **57.9** | 42.6 | 51.6 | 35.5 | 22 | 20 | 19.6 |
| GET 16 MiB | **571** | 304 | 413 | 61.8 | 58.9 | 252 | 242 |
| MIXED 64 KiB | **13,004** | 6,281 | 6,081 | 2,185 | 637 | 7,399 | 4,949 |
| HEAD 4 KiB | **49,162** | 48,537 | 27,761 | 9,703 | 9,899 | 33,534 | 32,624 |
| LIST 1000 keys | **1,138** | 464 | 126 | 89.3 | 93.5 | 352 | 348 |
| CHURN 4 KiB | **14,534** | 3,550 | 6,099 | 3,449 | 307 | 9,031 | 3,934 |

<!-- end -->

The slowest one percent of the requests took at least this many milliseconds:

<!-- table:k6-p99 -->

|  | noglobe | RustFS | MinIO | Garage | Garage, flushing | SeaweedFS | SeaweedFS, flushing |
|---|---:|---:|---:|---:|---:|---:|---:|
| PUT 4 KiB | 14.9 | 32.3 | 43.1 | 33.9 | 342 | 7 | 27.4 |
| GET 4 KiB | 2.9 | 3.7 | 4.7 | 14 | 13.6 | 3.9 | 4 |
| PUT 64 KiB | 19.8 | 24.8 | 42.7 | 40.8 | 344 | 18.4 | 42.1 |
| GET 64 KiB | 2.9 | 3.9 | 6.9 | 20.4 | 20.8 | 5 | 5 |
| PUT 1 MiB | 58.5 | 93.2 | 166 | 128 | 369 | 422 | 2,028 |
| GET 1 MiB | 8.5 | 16.8 | 25 | 48.1 | 50.7 | 15.4 | 17.1 |
| PUT 16 MiB | 2,040 | 232 | 2,093 | 732 | 2,214 | 1,197 | 2,566 |
| GET 16 MiB | 22.6 | 45.8 | 36.6 | 2,127 | 733 | 61.6 | 61.9 |
| MIXED 64 KiB | 13.6 | 23 | 22.8 | 27.6 | 143 | 10.7 | 25.6 |
| HEAD 4 KiB | 2.3 | 2.5 | 3.4 | 5.8 | 5.6 | 2.4 | 2.4 |
| LIST 1000 keys | 48.8 | 163 | 2,249 | 773 | 672 | 2,098 | 2,054 |
| CHURN 4 KiB | 7.1 | 19.4 | 15.8 | 26.1 | 795 | 10.6 | 23.5 |

<!-- end -->

ApacheBench, with 1, 32 and 128 connections, requests per second:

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
| PUT 4 KiB | **0.20** | 0.46 | 0.35 | 0.75 | 0.38 |
| GET 4 KiB | **0.08** | **0.08** | 0.14 | 0.53 | 0.17 |
| PUT 64 KiB | **0.42** | 0.71 | 0.62 | 1.12 | 0.95 |
| GET 64 KiB | 0.10 | **0.08** | 0.18 | 0.86 | 0.21 |
| PUT 1 MiB | 2.95 | 4.36 | **2.91** | 5.13 | 9.94 |
| GET 1 MiB | **0.50** | 0.64 | 0.94 | 2.47 | 0.69 |
| PUT 16 MiB | 46.8 | 57.6 | **45.6** | 73.2 | 158 |
| GET 16 MiB | **6.8** | 10.7 | 7.3 | 36.7 | 12.9 |

Highest memory of the process in MiB, without the file cache of the system:

| | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| Whole run | 670 | 370 | 777 | **42** | 1,444 |

noglobe writes more to the disk than the others for small objects: 29 KiB for an
object of 4 KiB (RustFS 9, MinIO 10) and 138 KiB for one of 64 KiB (59 and 55). Space
is filled with zeros in advance so that a flush has nothing but data to write, and
objects up to 16 KiB are written to the log and then to the database. That is the
price of the short waiting times; count on it when you choose SSDs.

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

Reading 4 KiB objects became about 7 % slower. We have not found the reason yet.

## Four servers

Four nodes with 1 CPU and 1 GiB of memory each, requests spread over all of them,
requests per second; the number after the size is the number of connections.

<!-- table:cluster -->

|  | noglobe | RustFS | MinIO | Garage |
|---|---:|---:|---:|---:|
| PUT 4 KiB, 32 | **3,990** | 702 | 479 | 1,974 |
| PUT 4 KiB, 256 | **5,366** | 621 | 412 | 2,043 |
| GET 4 KiB, 32 | **27,366** | 3,840 | 5,863 | 11,927 |
| GET 4 KiB, 256 | **61,317** | 4,329 | 6,480 | 13,564 |
| PUT 64 KiB, 32 | **921** | 444 | 403 | 873 |
| PUT 64 KiB, 256 | **1,631** | 340 | 492 | 842 |
| GET 64 KiB, 32 | **16,197** | 3,189 | 4,645 | 6,078 |
| GET 64 KiB, 256 | **25,573** | 3,407 | 4,873 | 6,319 |
| PUT 1 MiB, 32 | **239** | 177 | 126 | 139 |
| PUT 1 MiB, 256 | **235** | 133 | 94.4 | 133 |
| GET 1 MiB, 32 | **3,029** | 787 | 1,130 | 1,345 |
| GET 1 MiB, 256 | **3,371** | 788 | 1,363 | 1,382 |
| PUT 16 MiB, 16 | 17.4 | **25.8** | 21.6 | 8.4 |
| GET 16 MiB, 16 | 151 | 41.9 | **219** | 50.3 |

<!-- end -->

noglobe and Garage keep three full copies. RustFS and MinIO use erasure coding with
two data and two parity parts, which stores less and sends less over the network
for large objects.

One of the four nodes was killed while clients read and wrote 64 KiB objects:

<!-- table:killed -->

|  | Requests/s | Mean ms | p99 ms | Longest ms | Failed % |
|---|---:|---:|---:|---:|---:|
| noglobe | 2,237 | 28.5 | 214 | 2,061 | 0.06 |
| RustFS | 865 | 73 | 338 | 555 | 0.15 |
| MinIO | 861 | 73.5 | 423 | 674 | 0.15 |
| Garage | 1,641 | 38.9 | 124 | 209 | 0.08 |

<!-- end -->

## Limits

The load was raised step by step until a server stopped answering or most
requests failed. Each cell shows requests per second and the mean response time.
"Ended" means the test had stopped at an earlier step.

### Reading 4 KiB

<!-- table:limit-get-4kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 69,680<br>0.5 ms | 47,647<br>0.7 ms | 22,910<br>1.4 ms | 4,449<br>7.2 ms | 18,310<br>1.8 ms |
| 128 | 56,485<br>2.3 ms | 50,678<br>2.5 ms | 23,817<br>5.4 ms | 4,222<br>30.3 ms | 22,865<br>5.6 ms |
| 512 | 60,925<br>8.4 ms | 49,263<br>10.4 ms | 23,082<br>22.2 ms | 3,718<br>137 ms | 26,232<br>19.5 ms |
| 1,024 | 60,041<br>17.1 ms | 47,325<br>21.6 ms | 23,821<br>43 ms | 3,707<br>270 ms | 24,918<br>41 ms |
| 2,048 | 57,744<br>35.5 ms | 43,503<br>47.1 ms | 23,138<br>88.2 ms | 3,717<br>546 ms | 22,402<br>91 ms |
| 4,096 | 54,659<br>74.9 ms | 41,707<br>97.9 ms | 22,477<br>182 ms | 3,853<br>1,046 ms | 21,320<br>191 ms |
| 8,192 | 52,380<br>156 ms | 41,322<br>201 ms | 21,248<br>382 ms | 3,637<br>2,219 ms | 19,924<br>408 ms |
| 16,000 | 56,458<br>285 ms | 41,466<br>385 ms | 19,701<br>807 ms<br>0.3 % failed | 4,036<br>4,128 ms | 19,002<br>828 ms |

<!-- end -->

### Reading 64 KiB

<!-- table:limit-get-64kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 54,514<br>0.6 ms | 43,750<br>0.7 ms | 17,269<br>1.9 ms | 2,434<br>13.2 ms | 14,528<br>2.2 ms |
| 128 | 51,477<br>2.5 ms | 45,254<br>2.8 ms | 17,334<br>7.4 ms | 2,372<br>53.9 ms | 17,784<br>7.2 ms |
| 512 | 52,430<br>9.8 ms | 43,270<br>11.8 ms | 16,897<br>30.3 ms | 2,213<br>227 ms | 21,004<br>24.3 ms |
| 1,024 | 50,125<br>20.4 ms | 42,431<br>24.1 ms | 16,971<br>60.2 ms | 2,206<br>445 ms | 20,289<br>50.4 ms |
| 2,048 | 51,001<br>40.2 ms | 39,768<br>51.5 ms | 16,327<br>125 ms | 2,213<br>918 ms | 17,919<br>115 ms |
| 4,096 | 47,357<br>86.5 ms | 38,177<br>109 ms | 15,156<br>268 ms | 2,268<br>1,757 ms | 16,461<br>245 ms |
| 8,192 | 39,924<br>205 ms | 37,784<br>216 ms | 13,931<br>607 ms<br>0.9 % failed | 2,146<br>3,637 ms | 15,297<br>531 ms |
| 16,000 | 41,915<br>381 ms | 37,291<br>389 ms | 13,404<br>1,075 ms<br>10.7 % failed | 2,242<br>6,023 ms | 14,115<br>1,118 ms |

<!-- end -->

### Writing 64 KiB

<!-- table:limit-put-64kib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 32 | 5,993<br>5.3 ms | 1,895<br>16.9 ms | 2,787<br>11.5 ms | 1,732<br>18.5 ms | none finished |
| 128 | 7,130<br>17.9 ms | 1,361<br>93.7 ms | 2,636<br>48.4 ms | 1,515<br>84.1 ms | 3,516<br>36.4 ms |
| 512 | 8,823<br>57.5 ms | 1,822<br>270 ms | 2,615<br>181 ms | 1,313<br>376 ms | 3,415<br>149 ms |
| 1,024 | 8,947<br>114 ms | 1,282<br>802 ms | 2,096<br>457 ms | 1,274<br>796 ms | 3,445<br>298 ms |
| 2,048 | 9,538<br>218 ms | 1,503<br>1,485 ms | 2,025<br>686 ms<br>69.2 % failed | 1,258<br>1,617 ms | 3,217<br>624 ms |
| 4,096 | 8,924<br>446 ms | 1,187<br>3,210 ms | ended | 1,170<br>3,403 ms | 3,272<br>1,280 ms |
| 8,192 | 8,106<br>996 ms | 1,488<br>3,046 ms | ended | 977<br>7,108 ms | 3,009<br>2,587 ms |
| 16,000 | 8,584<br>1,886 ms | **crashed** | ended | 516<br>8,577 ms | **crashed** |

<!-- end -->

### Reading 16 MiB

<!-- table:limit-get-16mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 8 | 526<br>15.3 ms | 282<br>28.3 ms | 413<br>19.4 ms | 55.9<br>141 ms | 224<br>35.6 ms |
| 32 | 427<br>74.7 ms | 232<br>137 ms | 339<br>93.8 ms | 56.7<br>552 ms | 216<br>146 ms |
| 128 | 363<br>341 ms | 220<br>552 ms | 259<br>472 ms | 51.1<br>2,174 ms | 241<br>500 ms |
| 256 | 350<br>684 ms | 220<br>1,034 ms | 237<br>977 ms | 51.2<br>4,362 ms | 285<br>816 ms |
| 512 | 337<br>1,377 ms | 219<br>1,815 ms | 206<br>1,997 ms | none finished | 335<br>1,341 ms |
| 1,024 | 326<br>2,568 ms | 220<br>2,587 ms | 166<br>3,656 ms | none finished | 432<br>2,409 ms |

<!-- end -->

### Writing 16 MiB

<!-- table:limit-put-16mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 8 | 57.1<br>138 ms | 49.9<br>159 ms | 51.9<br>153 ms | 34.6<br>226 ms | none finished |
| 32 | 63.9<br>473 ms | 51.7<br>579 ms | 51.7<br>592 ms | 31.2<br>948 ms | 15.8<br>1,682 ms |
| 128 | 57.9<br>1,722 ms | 36.3<br>2,464 ms | 52.1<br>1,984 ms | 17.6<br>3,376 ms | **crashed** |
| 256 | 51.1<br>4,371 ms | 27.4<br>2,785 ms | 37.8<br>2,352 ms | 1.8<br>4,713 ms | ended |
| 512 | 51.1<br>4,827 ms | **crashed** | 15.4<br>3,785 ms | **crashed** | ended |
| 1,024 | 62.5<br>7,259 ms | ended | 36.8<br>3,665 ms | ended | ended |

<!-- end -->

### Reading 256 MiB

<!-- table:limit-get-256mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 1 | 11.4<br>87.3 ms | 8.6<br>115 ms | 7.4<br>133 ms | 1.8<br>536 ms | 14.6<br>68.1 ms |
| 4 | 34.8<br>115 ms | 20.8<br>188 ms | 30<br>131 ms | 3.2<br>1,117 ms | 13.6<br>292 ms |
| 16 | 35.6<br>439 ms | 12.8<br>1,084 ms | 29.6<br>510 ms | 3.2<br>4,341 ms | 12.8<br>1,161 ms |
| 64 | 25.6<br>2,096 ms | 10.4<br>4,666 ms | 15.4<br>2,490 ms | none finished | 11.4<br>3,771 ms |
| 256 | none finished | 11.4<br>4,488 ms | none finished | none finished | none finished |

<!-- end -->

### Writing 256 MiB

<!-- table:limit-put-256mib -->

| Connections | noglobe | RustFS | MinIO | Garage | SeaweedFS |
|---|---:|---:|---:|---:|---:|
| 1 | 1.2<br>712 ms | 1<br>908 ms | 1.2<br>776 ms | 1.2<br>679 ms | none finished |
| 4 | 2<br>1,388 ms | 3<br>1,283 ms | 3<br>1,272 ms | 2<br>1,820 ms | 1<br>3,044 ms |
| 16 | none finished | none finished | 0.7<br>4,013 ms | 0.5<br>3,963 ms | none finished |
| 64 | none finished | none finished | none finished | none finished | **crashed** |

<!-- end -->

"None finished" means that no request was complete when the step ended after a few
seconds, not that requests failed. SeaweedFS creates its volume files during the
first writes, which is why its first writing step is empty. Steps with 256 MiB objects are short because
the disk would fill up, so differences there are rough.
