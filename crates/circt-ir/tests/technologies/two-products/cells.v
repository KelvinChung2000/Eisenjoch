(* blackbox, bel = "TWO_PRODUCTS" *)
module TWO_PRODUCTS #(
	parameter IN_STAGE = 0, OUT_STAGE = 0,
	parameter [47:0] OUT_START = 0
) (
	input CK, CE, SR,
	input signed [17:0] A0, B0, A1, B1,
	input signed [47:0] C,
	output signed [47:0] P
);
endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL" *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) ((* chain_out = "COUT" *) output CO, output O, input A, B, (* chain_in = "CIN", dedicated *) input CI, input I0, I3); endmodule
(* blackbox, area = 1 *) module SB_DFF (output Q, input C, D); endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL", net_delay = 0 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
