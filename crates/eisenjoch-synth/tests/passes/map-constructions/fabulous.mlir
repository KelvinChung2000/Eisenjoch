// RUN: opt --technology=../../technologies/fabulous --passes=canonicalize,map-constructions,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @three(
// CHECK-COUNT-15: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @three(in %a : i16, in %b : i16, in %c : i16, out y : i16) {
  %0 = comb.add %a, %b, %c : i16
  hw.output %0 : i16
}

// CHECK-LABEL: hw.module @comparison(
// CHECK-COUNT-8: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @comparison(in %a : i12, in %b : i12, out y : i1) {
  %0 = comb.icmp uge %a, %b : i12
  hw.output %0 : i1
}
