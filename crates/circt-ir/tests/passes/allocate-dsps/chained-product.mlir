// RUN: opt --technology=technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @factor_goes_to_the_input_of_a_chain(
// CHECK: [[V0:%.+]] = comb.mul %a, %b : i9
// CHECK-NEXT: [[V1:%.+]] = comb.extract %c from 0 : (i9) -> i7
// CHECK-NEXT: [[V2:%.+]] = comb.concat [[V1]], %c0_i2 : i7, i2
// CHECK-NEXT: [[V3:%.+]] = comb.add [[V2]], %c : i9
// CHECK-NEXT: [[V4:%.+]] = comb.mul [[V0]], [[V3]] : i9
// CHECK-NEXT: hw.output [[V0]], [[V4]] : i9, i9
hw.module @factor_goes_to_the_input_of_a_chain(in %a : i9, in %b : i9, in %c : i9, out y : i9, out z : i9) {
  %c5_i9 = hw.constant 5 : i9
  %0 = comb.mul %a, %b : i9
  %1 = comb.mul %0, %c, %c5_i9 : i9
  hw.output %0, %1 : i9, i9
}

// CHECK-LABEL: hw.module @several_constants(
// CHECK: [[V0:%.+]] = comb.extract %a from 0 : (i9) -> i5
// CHECK-NEXT: [[V1:%.+]] = comb.concat [[V0]], %c0_i4 : i5, i4
// CHECK-NEXT: [[V2:%.+]] = comb.sub [[V1]], %a : i9
// CHECK-NEXT: [[V3:%.+]] = comb.mul %b, %c, [[V2]] : i9
// CHECK-NEXT: hw.output [[V3]] : i9
hw.module @several_constants(in %a : i9, in %b : i9, in %c : i9, out y : i9) {
  %c5_i9 = hw.constant 5 : i9
  %c3_i9 = hw.constant 3 : i9
  %0 = comb.mul %c5_i9, %a, %c3_i9, %b, %c : i9
  hw.output %0 : i9
}
