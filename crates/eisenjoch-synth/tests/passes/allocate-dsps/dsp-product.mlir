// RUN: opt --technology=../../technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @full_word(
// CHECK: [[V0:%.+]] = comb.mul %a, %b : i18
// CHECK-NEXT: hw.output [[V0]] : i18
hw.module @full_word(in %a : i18, in %b : i18, out y : i18) {
  %product = comb.mul %a, %b : i18
  hw.output %product : i18
}

// CHECK-LABEL: hw.module @narrower_than_the_word(
// CHECK: [[V0:%.+]] = comb.concat %c0_i24, %a : i24, i17
// CHECK-NEXT: [[V1:%.+]] = comb.concat %c0_i17, %b : i17, i24
// CHECK-NEXT: [[V2:%.+]] = comb.mul [[V0]], [[V1]] : i41
// CHECK-NEXT: [[V3:%.+]] = comb.concat %c0_i7, [[V2]] : i7, i41
// CHECK-NEXT: hw.output [[V3]] : i48
hw.module @narrower_than_the_word(in %a : i17, in %b : i24, out y : i48) {
  %a_zeros = hw.constant 0 : i31
  %a_wide = comb.concat %a_zeros, %a : i31, i17
  %b_zeros = hw.constant 0 : i24
  %b_wide = comb.concat %b_zeros, %b : i24, i24
  %product = comb.mul %a_wide, %b_wide : i48
  hw.output %product : i48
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
// CHECK: [[V0:%.+]] = comb.concat %c0_i16, %a : i16, i24
// CHECK-NEXT: [[V1:%.+]] = comb.mul [[V0]], %c54613_i40 : i40
// CHECK-NEXT: [[V2:%.+]] = comb.concat %c0_i5, [[V1]], %c0_i3 : i5, i40, i3
// CHECK-NEXT: hw.output [[V2]] : i48
hw.module @trailing_zeros(in %a : i24, out y : i48) {
  %a_zeros = hw.constant 0 : i24
  %a_wide = comb.concat %a_zeros, %a : i24, i24
  %factor = hw.constant 436904 : i48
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

// CHECK-LABEL: hw.module @computed_signs(
// CHECK: [[PRODUCT:%.+]] = comb.mul {{.+}} : i18
// CHECK: hw.output {{.+}} : i32
hw.module @computed_signs(in %a : i8, in %b : i8, in %s : i1, in %t : i1, out y : i32) {
  %a_signs = comb.replicate %s : (i1) -> i24
  %a_wide = comb.concat %a_signs, %a : i24, i8
  %b_signs = comb.replicate %t : (i1) -> i24
  %b_wide = comb.concat %b_signs, %b : i24, i8
  %product = comb.mul %a_wide, %b_wide : i32
  hw.output %product : i32
}
