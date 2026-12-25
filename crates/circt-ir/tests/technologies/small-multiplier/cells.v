(* blackbox *)
module MUL_12X9 #(parameter HOLDS = 0) (
	input CK, CE,
	input signed [12:0] A,
	input signed [9:0] B,
	output [20:0] P
);
endmodule
(* blackbox *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) (output CO, O, input A, B, CI, I0, I3); endmodule
(* blackbox *) module SB_DFF (output Q, input C, D); endmodule
