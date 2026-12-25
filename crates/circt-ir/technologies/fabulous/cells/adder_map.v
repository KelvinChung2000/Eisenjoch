module \$adder (
	input A, B, CARRY_IN,
	output Y, CARRY_OUT
);
	parameter _TECHMAP_CONSTMSK_CARRY_IN_ = 0;

	localparam SUM = 16'b1001_0110_1001_0110;
	generate
		if (_TECHMAP_CONSTMSK_CARRY_IN_)
			LUT4_HA #(.INIT(SUM), .I0MUX(1'b1)) _TECHMAP_REPLACE_ (.I1(A), .I2(B), .O(Y), .Co(CARRY_OUT));
		else
			LUT4_HA #(.INIT(SUM), .I0MUX(1'b1)) _TECHMAP_REPLACE_ (.I1(A), .I2(B), .Ci(CARRY_IN), .O(Y), .Co(CARRY_OUT));
	endgenerate
endmodule
