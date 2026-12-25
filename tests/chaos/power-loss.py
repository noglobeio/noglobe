#!/usr/bin/env python3
"""Runs inside the container of power-loss.sh. `write FILE` uploads objects and
notes each confirmed one in FILE; `check FILE` reads all of them back."""
import hashlib, json, os, random, sys, threading
import boto3
from botocore.config import Config

def client():
    cfg = Config(s3={"addressing_style": "path"}, retries={"max_attempts": 0}, connect_timeout=2, read_timeout=10)
    return boto3.client("s3", endpoint_url="http://127.0.0.1:9000", region_name="us-east-1", config=cfg,
        aws_access_key_id=os.environ["ACCESS_KEY"], aws_secret_access_key=os.environ["SECRET_KEY"])

mode, path = sys.argv[1:3]
if mode == "write":
    run, out, lock = os.urandom(4).hex(), open(path, "a"), threading.Lock()
    def writer(w):
        rnd, c, n = random.Random(f"{run}{w}"), client(), 0
        while True:
            size = rnd.choice([10, 4096, 16384, 16385, 65536, 200_000, 1 << 20, (1 << 20) + 1, 3_000_000])
            body, key, n = rnd.randbytes(size), f"{run}/{w}/{n}", n + 1
            try:
                if n % 40 == 0:  # two parts
                    body = rnd.randbytes(5 << 20) + body
                    up = c.create_multipart_upload(Bucket="power", Key=key)["UploadId"]
                    parts = [c.upload_part(Bucket="power", Key=key, UploadId=up, PartNumber=i, Body=b)["ETag"]
                             for i, b in ((1, body[:5 << 20]), (2, body[5 << 20:]))]
                    c.complete_multipart_upload(Bucket="power", Key=key, UploadId=up, MultipartUpload={
                        "Parts": [{"PartNumber": i + 1, "ETag": e} for i, e in enumerate(parts)]})
                else:
                    c.put_object(Bucket="power", Key=key, Body=body)
            except Exception:
                return  # the disk is gone
            with lock:
                out.write(json.dumps([key, hashlib.sha256(body).hexdigest()]) + "\n")
                out.flush()
    c = client()
    try:
        c.create_bucket(Bucket="power")
    except c.exceptions.ClientError:
        pass
    threads = [threading.Thread(target=writer, args=(w,)) for w in range(16)]
    [t.start() for t in threads]
    [t.join() for t in threads]
else:
    wanted, bad, lock = [json.loads(l) for l in open(path)], [], threading.Lock()
    def reader(part):
        c = client()
        for key, want in part:
            try:
                got = hashlib.sha256(c.get_object(Bucket="power", Key=key)["Body"].read()).hexdigest()
            except Exception as e:
                got = repr(e)
            if got != want:
                with lock:
                    bad.append((key, got))
    threads = [threading.Thread(target=reader, args=(wanted[i::8],)) for i in range(8)]
    [t.start() for t in threads]
    [t.join() for t in threads]
    print(f"confirmed {len(wanted)}, lost or wrong {len(bad)}", *bad[:5])
    sys.exit(bool(bad))
