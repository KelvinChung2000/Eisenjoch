(* blackbox *)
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
