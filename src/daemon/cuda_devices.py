"""Print physical GPU UUIDs in this process's CUDA visibility order."""
import ctypes as c
import sys
import uuid


def check(code):
    if code:
        raise RuntimeError(f"CUDA driver error {code}")


driver = c.CDLL("libcuda.so.1")
check(driver.cuInit(0))
devices = []
for index in range(int(sys.argv[1])):
    device = c.c_int()
    check(driver.cuDeviceGet(c.byref(device), index))
    value = c.create_string_buffer(16)
    check(driver.cuDeviceGetUuid(value, device))
    devices.append(f"GPU-{uuid.UUID(bytes=value.raw)}")
print(",".join(devices))
