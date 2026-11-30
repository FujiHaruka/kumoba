import os, select, errno
p=os.path.join(os.getcwd(),'f')
if os.path.exists(p): os.unlink(p)
os.mkfifo(p)
r=os.open(p, os.O_RDONLY|os.O_NONBLOCK)
def st():
    pl=select.poll(); pl.register(r, select.POLLIN)
    ev=pl.poll(0)
    try:
        d=os.read(r,10); rd=repr(d)
    except OSError as e: rd=errno.errorcode[e.errno]
    return ev, rd
print('before', st())
w=os.open(p, os.O_WRONLY|os.O_NONBLOCK); print('while open', st()); os.close(w)
print('after', st())
os.unlink(p)
