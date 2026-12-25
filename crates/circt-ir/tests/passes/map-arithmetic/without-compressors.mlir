// RUN: opt --technology=technologies/fabulous --passes=map-arithmetic,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @three(
// CHECK-NOT:     comb.{{and|or}}
// CHECK-COUNT-17: hw.instance "adder_0[
// CHECK-COUNT-17: hw.instance "adder_1[
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @three(in %a : i16, in %b : i16, in %c : i16, out y : i16) {
  %0 = comb.add %a, %b, %c : i16
  hw.output %0 : i16
}

// CHECK-LABEL: hw.module @comparison(
// CHECK-NOT: hw.instance
// CHECK:     hw.instance "adder_0[0]" @"$adder"(A: %true: i1, B: %true: i1,
// CHECK-COUNT-12: hw.instance
// CHECK:     [[CARRY:%.+]].Y, {{.*}} = hw.instance "adder_0[13]" @"$adder"(A: %false: i1, B: %false: i1,
// CHECK-NOT: hw.instance
// CHECK:     hw.output [[CARRY]].Y : i1
hw.module @comparison(in %a : i12, in %b : i12, out y : i1) {
  %0 = comb.icmp uge %a, %b : i12
  hw.output %0 : i1
}
