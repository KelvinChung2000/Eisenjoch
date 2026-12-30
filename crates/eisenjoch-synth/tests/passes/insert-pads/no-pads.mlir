// RUN: opt --technology=../../technologies/fabulous --passes=insert-pads,insert-clock-buffers %s | FileCheck %s

// CHECK: hw.module @top(in %a : i1, out y : i1) {
// CHECK-NEXT: hw.output %a : i1
hw.module @top(in %a : i1, out y : i1) {
  hw.output %a : i1
}
