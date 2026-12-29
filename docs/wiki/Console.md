# Console

Open the server's address in a browser. The console is part of the server;
there is nothing else to install.

| Page | What it is for |
|---|---|
| **Overview** | Version, disks and health of this node |
| **Cluster** | Nodes, leader, disks, copies waiting for repair; check all stored data, spread it over new disks, remove a node, declare a disk lost |
| **Buckets** | Create buckets, browse folders, upload, preview, download, delete, [share](Buckets-and-objects.md#sharing) with links or make public, bucket policy, unfinished uploads, versions and deleted objects, lifecycle rules, encryption, object lock, tags, access from web pages, replication, notifications |
| **Targets** | Web hooks and S3 servers that buckets may send to |
| **My access keys** | Credentials for your S3 tools |
| **Users, Groups, Policies** | Who may do what; JSON editor that checks as you type |
| **Policy simulator** | Why something is allowed or refused |
| **Security center** | What needs attention: users without two-factor, root keys, old keys, missing TLS, public buckets |
| **Single sign-on (OIDC)** | Identity providers |
| **All access keys, Sessions** | Everything that is valid at the moment, with one click to end it |
| **My account** | Password, two-factor, own sessions |

The menu and the buttons show what your policies allow; see
[who may do what](Users-and-policies.md#who-may-do-what-in-the-console). The server
decides about each request again. An address you have no right to shows an
explanation instead of data.

**Connect an application**, on the page of a bucket, creates an access key that works for this bucket
only, and shows the first lines of code for it in nine languages.

**Upload form**, next to it, makes the HTML of a form for your website: visitors without an account
can send files into one folder, up to the size and the date you choose. The form has a key of its own
that can only store files in this folder; deactivate the key to end the form. A visitor's file replaces
one of the same name, so turn on versioning if that matters. The console must be open over HTTPS or
on localhost, because the browser signs the form.

When you upload, **Keep for** decides how long the server keeps the files;
[later it deletes them](Buckets-and-objects.md#files-that-end-by-themselves). Uploads run directly to the server. Files over 64 MiB are sent in parts, four at a time, and a part is
repeated when the connection breaks, so files of terabytes work too; keep the page open meanwhile. Uploading a file with an existing name asks before it replaces
anything. Deleting a folder or a bucket asks you to type its name.
