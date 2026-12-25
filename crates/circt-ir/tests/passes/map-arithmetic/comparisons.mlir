// RUN: opt --technology=technologies/xc7 --passes=map-arithmetic,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @narrow(
// CHECK: comb.icmp ult %a, %b : i8
hw.module @narrow(in %a : i8, in %b : i8, out y : i1) {
  %0 = comb.icmp ult %a, %b : i8
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @unsigned(
// CHECK-COUNT-4: comb.icmp eq {{.*}} : i3
// CHECK:         hw.instance "adder_0[0]" @"$adder"<FIRST: i1 = true, WIDTH: i32 = 4>({{.*}}, CARRY: %true: i1,
// CHECK-NOT:     hw.instance
// CHECK:         hw.output
hw.module @unsigned(in %a : i12, in %b : i12, out x : i1, out y : i1) {
  %0 = comb.icmp ult %a, %b : i12
  %1 = comb.icmp uge %a, %b : i12
  hw.output %0, %1 : i1, i1
}

// CHECK-LABEL: hw.module @signed(
// CHECK:     hw.instance "adder_0[0]" @"$adder"<FIRST: i1 = true, WIDTH: i32 = 4>
// CHECK-NOT: hw.instance
// CHECK:     hw.output
hw.module @signed(in %a : i12, in %b : i12, out y : i1) {
  %0 = comb.icmp sle %a, %b : i12
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @zero_extended(
// CHECK-NOT: hw.instance
// CHECK:     hw.output
hw.module @zero_extended(in %a : i8, in %b : i8, out y : i1) {
  %zero = hw.constant 0 : i4
  %0 = comb.concat %zero, %a : i4, i8
  %1 = comb.concat %zero, %b : i4, i8
  %2 = comb.icmp ult %0, %1 : i12
  hw.output %2 : i1
}

// CHECK-LABEL: hw.module @constant(
// CHECK-COUNT-3: hw.instance {{.*}}WIDTH: i32 = 4>
// CHECK-NOT: hw.instance
// CHECK:     hw.output
hw.module @constant(in %a : i72, out y : i1) {
  %0 = hw.constant 0x5a5a5a5a5a5a5a5a5a : i72
  %1 = comb.icmp ult %a, %0 : i72
  hw.output %1 : i1
}

// CHECK-LABEL: hw.module @shared_with_a_difference(
// CHECK-DAG: comb.extract [[HIGH:%.+]].Y from 4 : (i5) -> i1
// CHECK-DAG: hw.instance "adder_0[0]"
// CHECK-DAG: hw.instance "adder_0[1]"
// CHECK-DAG: [[HIGH]].Y, {{.*}} = hw.instance "adder_0[2]"
// CHECK-NOT: hw.instance
// CHECK:     hw.output
hw.module @shared_with_a_difference(in %a : i12, in %b : i12, out d : i12, out u : i1, out s : i1) {
  %0 = comb.sub %a, %b : i12
  %1 = comb.icmp ult %a, %b : i12
  %2 = comb.icmp sge %a, %b : i12
  hw.output %0, %1, %2 : i12, i1, i1
}
