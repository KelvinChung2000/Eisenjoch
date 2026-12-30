// RUN: opt --technology=../../technologies/xc7 --passes=canonicalize,map-constructions,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @narrow(
// CHECK: comb.icmp ult %a, %b : i8
hw.module @narrow(in %a : i8, in %b : i8, out y : i1) {
  %0 = comb.icmp ult %a, %b : i8
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @unsigned(
// CHECK-COUNT-1: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @unsigned(in %a : i12, in %b : i12, out x : i1, out y : i1) {
  %0 = comb.icmp ult %a, %b : i12
  %1 = comb.icmp uge %a, %b : i12
  hw.output %0, %1 : i1, i1
}

// CHECK-LABEL: hw.module @signed(
// CHECK-COUNT-1: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @signed(in %a : i12, in %b : i12, out y : i1) {
  %0 = comb.icmp sle %a, %b : i12
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @zero_extended(
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @zero_extended(in %a : i8, in %b : i8, out y : i1) {
  %zero = hw.constant 0 : i4
  %0 = comb.concat %zero, %a : i4, i8
  %1 = comb.concat %zero, %b : i4, i8
  %2 = comb.icmp ult %0, %1 : i12
  hw.output %2 : i1
}

// CHECK-LABEL: hw.module @constant(
// CHECK-COUNT-3: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @constant(in %a : i72, out y : i1) {
  %0 = hw.constant 0x5a5a5a5a5a5a5a5a5a : i72
  %1 = comb.icmp ult %a, %0 : i72
  hw.output %1 : i1
}

// CHECK-LABEL: hw.module @shared_with_a_difference(
// CHECK-COUNT-3: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @shared_with_a_difference(in %a : i12, in %b : i12, out d : i12, out u : i1, out s : i1) {
  %0 = comb.sub %a, %b : i12
  %1 = comb.icmp ult %a, %b : i12
  %2 = comb.icmp sge %a, %b : i12
  hw.output %0, %1, %2 : i12, i1, i1
}

// CHECK-LABEL: hw.module @carry_from_a_net(
// CHECK-COUNT-1: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @carry_from_a_net(in %a : i8, in %b : i8, in %c : i1, out y : i1) {
  %true = hw.constant true
  %0 = comb.xor %c, %true : i1
  %1 = comb.concat %a, %c : i8, i1
  %2 = comb.concat %b, %0 : i8, i1
  %3 = comb.icmp uge %1, %2 : i9
  hw.output %3 : i1
}
