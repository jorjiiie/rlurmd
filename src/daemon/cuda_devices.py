"""Print physical GPU UUIDs in this process's CUDA visibility order."""
import ctypes as c
import sys
import uuid


def check(code):
    if code:
        raise RuntimeError(f"CUDA driver error {code}")


driver = c.CDLL("libcuda.so.1")
check(driver.cuInit(0))
requested = int(sys.argv[1])
visible = c.c_int()
check(driver.cuDeviceGetCount(c.byref(visible)))
if requested > visible.value:
    sys.exit(f"requested {requested} GPUs but CUDA sees only {visible.value}")
devices = []
for index in range(requested):
    device = c.c_int()
    check(driver.cuDeviceGet(c.byref(device), index))
    value = c.create_string_buffer(16)
    check(driver.cuDeviceGetUuid(value, device))
    devices.append(f"GPU-{uuid.UUID(bytes=value.raw)}")
print(",".join(devices))
