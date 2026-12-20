"""How much two pictures differ.
usage: ppmdiff.py A.ppm B.ppm"""
import numpy as np,glob,os,sys
def ppm(f):
    b=open(f,'rb').read(); p=b.split(b'\n',3); w,h=map(int,p[1].split()); return np.frombuffer(p[3],np.uint8)[:w*h*3].reshape(h,w,3).astype(int)
a,b=ppm(sys.argv[1]),ppm(sys.argv[2]); d=abs(a-b); print('mean',d.mean(),'max',d.max(),'pixels',(d.max(2)>0).sum())
