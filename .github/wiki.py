# wiki.py DIR: docs/wiki as pages of the GitHub wiki, into DIR
import glob, os, re, shutil, sys
T = sys.argv[1]
for old in glob.glob(T + '/*.md'):
    os.remove(old)
for page in glob.glob('docs/wiki/*.md'):
    shutil.copy(page, T)
pages = {os.path.basename(p)[:-3] for p in glob.glob(T + '/*.md')}
for p in glob.glob(T+'/*.md'):
    t=open(p).read()
    def f(m):
        u,a=(m[1].split('#')+[''])[:2]
        if u.startswith('http') or not u: return m[0]
        b=u[:-3] if u.endswith('.md') else u
        n=b if '/' not in b and b in pages else 'https://github.com/noglobeio/noglobe/blob/main/'+os.path.normpath('docs/wiki/'+u)
        return ']('+n+('#'+a if a else '')+')'
    open(p,'w').write(re.sub(r'\]\(([^)\s]+)\)',f,t))
order=['Quick-start','Installation','Configuration','Disks-and-file-systems','Cluster','Console','Buckets-and-objects','Users-and-policies','Single-sign-on','Security','Notifications-and-replication','S3-API','Console-API','Clients','Command-line','Monitoring','Backup-and-recovery','Performance','Limits','Troubleshooting']
if set(order) | {'Home'} != pages:
    sys.exit(f'.github/wiki.py: the order lacks or has too many pages: {pages ^ (set(order) | {"Home"})}')
open(T+'/_Sidebar.md','w').write('**[noglobe](Home)**\n\n'+''.join(f'- [{o.replace("-"," ")}]({o})\n' for o in order)+'\n[Website](https://noglobe.io) · [Downloads](https://github.com/noglobeio/noglobe/releases)\n')
open(T+'/_Footer.md','w').write('These pages come from [docs/wiki](https://github.com/noglobeio/noglobe/tree/main/docs/wiki): propose changes there. [noglobe.io](https://noglobe.io)\n')
