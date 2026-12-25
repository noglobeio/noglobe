"""presign.py ENDPOINT ACCESS_KEY SECRET_KEY BUCKET put|get KEY -> address"""
import sys
import boto3
from botocore.config import Config
endpoint, ak, sk, bucket, op, key = sys.argv[1:]
s3 = boto3.client("s3", endpoint_url=endpoint, region_name="us-east-1", aws_access_key_id=ak, aws_secret_access_key=sk,
                  config=Config(signature_version="s3v4", s3={"addressing_style": "path"}))
print(s3.generate_presigned_url(f"{op}_object", Params={"Bucket": bucket, "Key": key}, ExpiresIn=3600))
