(* blackbox, bel = "MULTIPLIER_9" *)
module MULT9 (input signed [8:0] A, B, output signed [17:0] P);
endmodule
(* blackbox, bel = "MULTIPLIER_18" *)
module MULT18 (input signed [17:0] A, B, output signed [35:0] P);
endmodule
(* blackbox, bel = "MULTIPLIER_27" *)
module MAC27 #(parameter SOURCE = 0) (
	input signed [26:0] A,
	input signed [17:0] B,
	input signed [47:0] C,
	(* chain_in = "PCIN", dedicated *) input signed [47:0] PCIN,
	output signed [47:0] P,
	(* chain_out = "PCOUT" *) output signed [47:0] PCOUT
);
endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL" *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) ((* chain_out = "COUT" *) output CO, output O, input A, B, (* chain_in = "CIN", dedicated *) input CI, input I0, I3); endmodule
(* blackbox, area = 1 *) module SB_DFF (output Q, input C, D); endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL", net_delay = 0 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
