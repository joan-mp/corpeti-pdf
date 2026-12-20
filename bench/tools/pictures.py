"""Pictures of the first three pages of every test file (pdf.js corpus, babel, maps)
from WORK/corpeti_prev against target/release/corpeti: lists every page that differs.
usage: pictures.py   (about 2 minutes)"""
import subprocess,glob,os,re,numpy as np
from PIL import Image
from concurrent.futures import ThreadPoolExecutor
S=os.path.expanduser('~/projects/corpeti-bench/work/'); N=os.path.expanduser('~/projects/corpeti-pdf/target/release/corpeti')
F=sorted(glob.glob(os.path.expanduser('~/projects/corpeti-bench/corpus/**/*.pdf'),recursive=True))+glob.glob(os.path.expanduser('~/projects/corpeti-bench/arena-round/*babel*'))+glob.glob(os.path.expanduser('~/projects/corpeti-bench/maps/*/*.pdf'))
def r(b,f,p,o):
    try: subprocess.run([b,'render',f,str(p),o,'1000'],capture_output=True,timeout=60,env=dict(os.environ,RAYON_NUM_THREADS='2'))
    except subprocess.TimeoutExpired: return None
    if not os.path.exists(o): return None
    a=np.asarray(Image.open(o)).astype(int); os.remove(o); return a
def one(x):
    i,f=x; res=[]
    for p in (1,2,3):
        a=r(S+'corpeti_prev',f,p,f'{S}pa{i}.ppm'); b=r(N,f,p,f'{S}pb{i}.ppm')
        if a is None and b is None: break
        if a is None or b is None or a.shape!=b.shape: res.append(f'{os.path.basename(f)} p{p} ONE FAILED'); continue
        d=np.abs(a-b).max(2)
        if d.max(): res.append(f'{os.path.basename(f):44} p{p} max {d.max():3} pixels {(d>0).sum()} over 8: {(d>8).sum()}')
    return res
with ThreadPoolExecutor(8) as e:
    for q in e.map(one,enumerate(F)):
        for l in q: print(l,flush=True)
print(len(F),'files')
