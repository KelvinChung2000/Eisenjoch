(* blackbox *)
module MULT9 (input signed [8:0] A, B, output signed [17:0] P);
endmodule
(* blackbox *)
module MULT18 (input signed [17:0] A, B, output signed [35:0] P);
endmodule
(* blackbox *)
module MAC27 #(parameter SOURCE = 0) (
	input signed [26:0] A,
	input signed [17:0] B,
	input signed [47:0] C, PCIN,
	output signed [47:0] P, PCOUT
);
endmodule
(* blackbox *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) (output CO, O, input A, B, CI, I0, I3); endmodule
(* blackbox *) module SB_DFF (output Q, input C, D); endmodule
