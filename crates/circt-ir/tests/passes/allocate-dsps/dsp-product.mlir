// RUN: opt --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @full_word(
// CHECK: [[V0:%.+]] = comb.mul %a, %b : i18
// CHECK-NEXT: hw.output [[V0]] : i18
hw.module @full_word(in %a : i18, in %b : i18, out y : i18) {
  %product = comb.mul %a, %b : i18
  hw.output %product : i18
}

// CHECK-LABEL: hw.module @narrower_than_the_word(
// CHECK: [[V0:%.+]] = comb.concat %c0_i9, %a : i9, i8
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i8, %b : i8, i9
// CHECK-NEXT: [[V2:%.+]] = comb.mul [[V0]], [[V1]] : i17
// CHECK-NEXT: [[V3:%.+]] = comb.concat %c0_i7, [[V2]] : i7, i17
// CHECK-NEXT: hw.output [[V3]] : i24
hw.module @narrower_than_the_word(in %a : i8, in %b : i9, out y : i24) {
  %a_zeros = hw.constant 0 : i16
  %a_wide = comb.concat %a_zeros, %a : i16, i8
  %b_zeros = hw.constant 0 : i15
  %b_wide = comb.concat %b_zeros, %b : i15, i9
  %product = comb.mul %a_wide, %b_wide : i24
  hw.output %product : i24
}

// CHECK-LABEL: hw.module @signed(
// CHECK: [[V0:%.+]] = comb.extract %a from 17 : (i18) -> i1
// CHECK-NEXT: [[V1:%.+]] = comb.extract %b from 24 : (i25) -> i1
// CHECK-NEXT: [[V2:%.+]] = comb.replicate [[V0]] : (i1) -> i25
// CHECK-NEXT: [[V3:%.+]] = comb.concat [[V2]], %a : i25, i18
// CHECK-NEXT: [[V4:%.+]] = comb.replicate [[V1]] : (i1) -> i18
// CHECK-NEXT: [[V5:%.+]] = comb.concat [[V4]], %b : i18, i25
// CHECK-NEXT: [[V6:%.+]] = comb.mul [[V3]], [[V5]] : i43
// CHECK-NEXT: [[V7:%.+]] = comb.extract [[V6]] from 42 : (i43) -> i1
// CHECK-NEXT: [[V8:%.+]] = comb.replicate [[V7]] : (i1) -> i5
// CHECK-NEXT: [[V9:%.+]] = comb.concat [[V8]], [[V6]] : i5, i43
// CHECK-NEXT: hw.output [[V9]] : i48
hw.module @signed(in %a : i18, in %b : i25, out y : i48) {
  %a_sign = comb.extract %a from 17 : (i18) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i30
  %a_wide = comb.concat %a_signs, %a : i30, i18
  %b_sign = comb.extract %b from 24 : (i25) -> i1
  %b_signs = comb.replicate %b_sign : (i1) -> i23
  %b_wide = comb.concat %b_signs, %b : i23, i25
  %product = comb.mul %a_wide, %b_wide : i48
  hw.output %product : i48
}

// CHECK-LABEL: hw.module @trailing_zeros(
// CHECK: [[V0:%.+]] = comb.concat %c0_i13, %a : i13, i24
// CHECK-NEXT: [[V1:%.+]] = comb.mul [[V0]], %c6805_i37 : i37
// CHECK-NEXT: [[V2:%.+]] = comb.concat %c0_i8, [[V1]], %c0_i3 : i8, i37, i3
// CHECK-NEXT: hw.output [[V2]] : i48
hw.module @trailing_zeros(in %a : i24, out y : i48) {
  %a_zeros = hw.constant 0 : i24
  %a_wide = comb.concat %a_zeros, %a : i24, i24
  %factor = hw.constant 54440 : i48
  %product = comb.mul %a_wide, %factor : i48
  hw.output %product : i48
}

// CHECK-LABEL: hw.module @signed_constant(
// CHECK: [[V0:%.+]] = comb.extract %a from 15 : (i16) -> i1
// CHECK-NEXT: [[V1:%.+]] = comb.replicate [[V0]] : (i1) -> i16
// CHECK-NEXT: [[V2:%.+]] = comb.concat [[V1]], %a : i16, i16
// CHECK-NEXT: [[V3:%.+]] = comb.mul [[V2]], %c-21845_i32 : i32
// CHECK-NEXT: [[V4:%.+]] = comb.extract [[V3]] from 31 : (i32) -> i1
// CHECK-NEXT: [[V5:%.+]] = comb.replicate [[V4]] : (i1) -> i8
// CHECK-NEXT: [[V6:%.+]] = comb.concat [[V5]], [[V3]] : i8, i32
// CHECK-NEXT: hw.output [[V6]] : i40
hw.module @signed_constant(in %a : i16, out y : i40) {
  %a_sign = comb.extract %a from 15 : (i16) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i24
  %a_wide = comb.concat %a_signs, %a : i24, i16
  %factor = hw.constant -21845 : i40
  %product = comb.mul %a_wide, %factor : i40
  hw.output %product : i40
}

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
// CHECK-NEXT: [[V3:%.+]] = comb.mul %b, [[V2]] : i9
// CHECK-NEXT: hw.output [[V3]] : i9
hw.module @several_constants(in %a : i9, in %b : i9, out y : i9) {
  %c5_i9 = hw.constant 5 : i9
  %c3_i9 = hw.constant 3 : i9
  %0 = comb.mul %c5_i9, %a, %c3_i9, %b : i9
  hw.output %0 : i9
}
