// RUN: opt --technology=technologies/xc7 --passes=map-arithmetic,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @three(
// CHECK:         comb.xor %a, %b, {{%.+}} : i16
// CHECK-COUNT-4: hw.instance "adder_0[
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @three(in %a : i16, in %b : i16, in %c : i16, out y : i16) {
  %0 = comb.add %a, %b : i16
  %1 = comb.sub %0, %c : i16
  hw.output %1 : i16
}

// CHECK-LABEL: hw.module @five_with_single_bits(
// CHECK-COUNT-4: hw.instance "adder_0[
// CHECK-COUNT-4: hw.instance "adder_1[
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @five_with_single_bits(in %a : i16, in %b : i16, in %c : i16, in %d : i16, in %e : i16, in %s : i1, in %t : i1, out y : i16) {
  %zero = hw.constant 0 : i15
  %0 = comb.concat %zero, %s : i15, i1
  %1 = comb.concat %zero, %t : i15, i1
  %2 = comb.add %a, %b, %c, %d, %e, %0, %1 : i16
  hw.output %2 : i16
}

// CHECK-LABEL: hw.module @shared_partial_sum(
// CHECK-COUNT-4: hw.instance "adder_0[
// CHECK-COUNT-4: hw.instance "adder_1[
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @shared_partial_sum(in %a : i16, in %b : i16, in %c : i16, out x : i16, out y : i16) {
  %0 = comb.add %a, %b : i16
  %1 = comb.add %0, %c : i16
  hw.output %0, %1 : i16, i16
}
