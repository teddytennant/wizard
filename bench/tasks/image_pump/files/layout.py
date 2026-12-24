def packets(size, patches, block):
    for lo,hi,key,offset in sorted(patches):
        for p in range(lo,hi,block):
            yield p,key,offset+p-lo,min(hi-p,block)
