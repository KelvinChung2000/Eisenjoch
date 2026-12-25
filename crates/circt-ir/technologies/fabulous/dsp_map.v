// The multiplier with an accumulator of the DSP tile in the FABulous project template.

module \$__MUL8X8 #(
	parameter A_SIGNED = 0,
	parameter B_SIGNED = 0,
	parameter A_REGS = 0,
	parameter B_REGS = 0,
	parameter C_REGS = 0,
	parameter OUTPUT_REGS = 0,
	parameter ADDEND = "NONE",
	parameter NEGATE = "NONE"
) (
	input CLK,
	input [7:0] A,
	input [7:0] B,
	input [19:0] C,
	input RST_ACC,
	output [19:0] Y
);
	MULADD #(
		.A_reg(A_REGS != 0),
		.B_reg(B_REGS != 0),
		.C_reg(C_REGS != 0),
		.ACC(ADDEND == "OUTPUT"),
		.signExtension(A_SIGNED != 0),
		.ACCout(OUTPUT_REGS != 0)
	) _TECHMAP_REPLACE_ (
		.A7(A[7]), .A6(A[6]), .A5(A[5]), .A4(A[4]),
		.A3(A[3]), .A2(A[2]), .A1(A[1]), .A0(A[0]),
		.B7(B[7]), .B6(B[6]), .B5(B[5]), .B4(B[4]),
		.B3(B[3]), .B2(B[2]), .B1(B[1]), .B0(B[0]),
		.C19(C[19]), .C18(C[18]), .C17(C[17]), .C16(C[16]),
		.C15(C[15]), .C14(C[14]), .C13(C[13]), .C12(C[12]),
		.C11(C[11]), .C10(C[10]), .C9(C[9]), .C8(C[8]),
		.C7(C[7]), .C6(C[6]), .C5(C[5]), .C4(C[4]),
		.C3(C[3]), .C2(C[2]), .C1(C[1]), .C0(C[0]),
		.Q19(Y[19]), .Q18(Y[18]), .Q17(Y[17]), .Q16(Y[16]),
		.Q15(Y[15]), .Q14(Y[14]), .Q13(Y[13]), .Q12(Y[12]),
		.Q11(Y[11]), .Q10(Y[10]), .Q9(Y[9]), .Q8(Y[8]),
		.Q7(Y[7]), .Q6(Y[6]), .Q5(Y[5]), .Q4(Y[4]),
		.Q3(Y[3]), .Q2(Y[2]), .Q1(Y[1]), .Q0(Y[0]),
		.clr(RST_ACC),
		.CLK(CLK)
	);
endmodule
